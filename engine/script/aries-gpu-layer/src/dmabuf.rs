//! A linear Vulkan image whose memory is exported as a dmabuf.
//!
//! The image is allocated on the window renderer's own Vulkan device, so the
//! window samples it as an ordinary wgpu texture. WebGL imports the dmabuf
//! into EGL (`EGL_EXT_image_dma_buf_import`) and renders into it, so one piece
//! of GPU memory serves both sides and no pixel ever visits the CPU.
//!
//! Why linear: wgpu 29 does not enable `VK_EXT_image_drm_format_modifier`, so
//! tiled images with driver-chosen modifiers cannot be described to EGL. A
//! linear image has a fixed, portable layout (modifier 0). The cost is a
//! slower sampling path on some GPUs; it is still far cheaper than a read-back.
//!
//! Needs on the window device: Vulkan backend with `VK_KHR_external_memory_fd`
//! and `VK_EXT_external_memory_dma_buf` (wgpu-hal enables both when the driver
//! has them). Everything else returns an error and the canvas keeps the
//! read-back path.

use std::os::fd::{FromRawFd, OwnedFd};

use ash::vk;

/// `DRM_FORMAT_ABGR8888`: bytes R, G, B, A in memory, which is exactly
/// `VK_FORMAT_R8G8B8A8_UNORM`.
pub const DRM_FORMAT_ABGR8888: u32 = u32::from_le_bytes(*b"AB24");
/// `DRM_FORMAT_MOD_LINEAR`.
pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;

/// One dmabuf-backed RGBA8 image.
pub struct DmabufImage {
    /// The image as the window's wgpu device sees it (RGBA8, sampleable).
    pub texture: wgpu::Texture,
    pub width: u32,
    pub height: u32,
    /// The dmabuf. Import it with EGL; closing the fd does not free the memory
    /// while an EGL image or the texture still uses it.
    pub fd: OwnedFd,
    /// Bytes per row of the dmabuf plane.
    pub stride: u32,
    pub offset: u32,
    pub fourcc: u32,
    pub modifier: u64,
}

impl DmabufImage {
    /// Allocate a `width` x `height` image on `device`.
    pub fn allocate(device: &wgpu::Device, width: u32, height: u32) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("empty dmabuf image".to_owned());
        }
        // SAFETY: the guard is only used inside this block to read raw handles
        // and to wrap the image we create; every Vulkan object created here is
        // either handed to wgpu (image, with a callback that frees it and its
        // memory) or destroyed on the error paths below.
        let hal_texture;
        let fd;
        let stride;
        let offset;
        {
            let guard = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }
                .ok_or_else(|| "the window renderer is not on Vulkan".to_owned())?;
            let enabled = guard.enabled_device_extensions();
            let has = |name: &std::ffi::CStr| enabled.iter().any(|extension| *extension == name);
            if !has(ash::khr::external_memory_fd::NAME)
                || !has(ash::ext::external_memory_dma_buf::NAME)
            {
                return Err("the Vulkan device lacks dmabuf external memory".to_owned());
            }
            let raw = guard.raw_device().clone();
            let instance = guard.shared_instance().raw_instance().clone();
            let physical = guard.raw_physical_device();
            // A software device (llvmpipe, lavapipe) has no dmabuf to share
            // with a hardware GL context; refuse it before touching memory.
            let device_properties =
                unsafe { instance.get_physical_device_properties(physical) };
            if device_properties.device_type == vk::PhysicalDeviceType::CPU {
                return Err("the Vulkan device is a software renderer".to_owned());
            }

            let usage = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC;
            // Ask the driver whether a linear, sampleable, exportable image of
            // this size exists before allocating.
            let mut external_info = vk::PhysicalDeviceExternalImageFormatInfo::default()
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let format_info = vk::PhysicalDeviceImageFormatInfo2::default()
                .format(vk::Format::R8G8B8A8_UNORM)
                .ty(vk::ImageType::TYPE_2D)
                .tiling(vk::ImageTiling::LINEAR)
                .usage(usage)
                .push_next(&mut external_info);
            let mut external_properties = vk::ExternalImageFormatProperties::default();
            let mut properties =
                vk::ImageFormatProperties2::default().push_next(&mut external_properties);
            unsafe {
                instance.get_physical_device_image_format_properties2(
                    physical,
                    &format_info,
                    &mut properties,
                )
            }
            .map_err(|error| format!("linear dmabuf images are not supported: {error:?}"))?;
            let max = properties.image_format_properties.max_extent;
            if width > max.width || height > max.height {
                return Err("dmabuf image larger than the driver allows".to_owned());
            }
            if !external_properties
                .external_memory_properties
                .external_memory_features
                .contains(vk::ExternalMemoryFeatureFlags::EXPORTABLE)
            {
                return Err("the driver cannot export linear images as dmabuf".to_owned());
            }

            let mut external_image = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let image_info = vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_2D)
                .format(vk::Format::R8G8B8A8_UNORM)
                .extent(vk::Extent3D { width, height, depth: 1 })
                .mip_levels(1)
                .array_layers(1)
                .samples(vk::SampleCountFlags::TYPE_1)
                .tiling(vk::ImageTiling::LINEAR)
                .usage(usage)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut external_image);
            let image = unsafe { raw.create_image(&image_info, None) }
                .map_err(|error| format!("vkCreateImage failed: {error:?}"))?;

            let requirements = unsafe { raw.get_image_memory_requirements(image) };
            // Reserve before allocating: when the budget (or the system) is
            // short, refuse here instead of letting the kernel reject a later
            // command stream with -ENOMEM, which aborts the process in Mesa.
            let Some(reservation) =
                crate::memory_budget().try_reserve(crate::BudgetOwner::SharedImage, requirements.size)
            else {
                unsafe { raw.destroy_image(image, None) };
                return Err(format!(
                    "GPU memory budget is full ({})",
                    crate::memory_budget().report()
                ));
            };
            let memory_properties = unsafe { instance.get_physical_device_memory_properties(physical) };
            let candidates = (0..memory_properties.memory_type_count)
                .filter(|index| requirements.memory_type_bits & (1 << index) != 0);
            // A buffer shared with another driver (GL) is mapped by that driver
            // too, so it must be placeable in system-visible memory. On an
            // integrated GPU the "device local" heap is a small carve-out of
            // the same RAM (2 GB on the test machine, shared with the window
            // and the page rasteriser); filling it makes the kernel reject
            // the command stream with -ENOMEM, which aborts the process inside
            // Mesa. So integrated GPUs take host-visible memory first, and
            // discrete GPUs keep VRAM first.
            let integrated = device_properties.device_type == vk::PhysicalDeviceType::INTEGRATED_GPU;
            let has_flag = |index: u32, flag: vk::MemoryPropertyFlags| {
                memory_properties.memory_types[index as usize].property_flags.contains(flag)
            };
            let system_visible = |index: &u32| {
                has_flag(*index, vk::MemoryPropertyFlags::HOST_VISIBLE)
                    && !has_flag(*index, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            };
            let device_local = |index: &u32| has_flag(*index, vk::MemoryPropertyFlags::DEVICE_LOCAL);
            let memory_type = if integrated {
                candidates
                    .clone()
                    .find(system_visible)
                    .or_else(|| candidates.clone().find(device_local))
            } else {
                candidates
                    .clone()
                    .find(device_local)
                    .or_else(|| candidates.clone().find(system_visible))
            }
            .or_else(|| candidates.clone().next());
            let Some(memory_type) = memory_type else {
                unsafe { raw.destroy_image(image, None) };
                return Err("no memory type for the dmabuf image".to_owned());
            };

            let mut export = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let allocate_info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type)
                .push_next(&mut export)
                .push_next(&mut dedicated);
            let memory = match unsafe { raw.allocate_memory(&allocate_info, None) } {
                Ok(memory) => memory,
                Err(error) => {
                    unsafe { raw.destroy_image(image, None) };
                    return Err(format!("vkAllocateMemory failed: {error:?}"));
                }
            };
            if let Err(error) = unsafe { raw.bind_image_memory(image, memory, 0) } {
                unsafe {
                    raw.free_memory(memory, None);
                    raw.destroy_image(image, None);
                }
                return Err(format!("vkBindImageMemory failed: {error:?}"));
            }

            let loader = ash::khr::external_memory_fd::Device::new(&instance, &raw);
            let fd_info = vk::MemoryGetFdInfoKHR::default()
                .memory(memory)
                .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let raw_fd = match unsafe { loader.get_memory_fd(&fd_info) } {
                Ok(raw_fd) => raw_fd,
                Err(error) => {
                    unsafe {
                        raw.free_memory(memory, None);
                        raw.destroy_image(image, None);
                    }
                    return Err(format!("vkGetMemoryFdKHR failed: {error:?}"));
                }
            };
            // SAFETY: the driver returned a new descriptor that we now own.
            fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

            let layout = unsafe {
                raw.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        array_layer: 0,
                    },
                )
            };
            // The dmabuf must be one plane whose rows hold at least a full
            // line of pixels, and the numbers must fit what EGL takes (i32).
            let min_pitch = u64::from(width) * 4;
            if layout.row_pitch < min_pitch
                || layout.row_pitch > i32::MAX as u64
                || layout.offset > i32::MAX as u64
            {
                unsafe {
                    raw.free_memory(memory, None);
                    raw.destroy_image(image, None);
                }
                return Err("the driver reported an unusable dmabuf layout".to_owned());
            }
            stride = layout.row_pitch as u32;
            offset = layout.offset as u32;

            let hal_descriptor = wgpu::hal::TextureDescriptor {
                label: Some("aries gpu layer"),
                size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUses::RESOURCE | wgpu::TextureUses::COPY_SRC,
                memory_flags: wgpu::hal::MemoryFlags::empty(),
                view_formats: Vec::new(),
            };
            let free_device = raw.clone();
            // wgpu runs this when the last reference to the texture goes away.
            let on_drop: wgpu::hal::DropCallback = Box::new(move || unsafe {
                // The budget bytes come back with the memory.
                let _reservation = reservation;
                free_device.destroy_image(image, None);
                free_device.free_memory(memory, None);
            });
            hal_texture = unsafe {
                guard.texture_from_raw(
                    image,
                    &hal_descriptor,
                    Some(on_drop),
                    wgpu::hal::vulkan::TextureMemory::External,
                )
            };
        }
        let descriptor = wgpu::TextureDescriptor {
            label: Some("aries gpu layer"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        };
        // SAFETY: `hal_texture` was made from this device, matches
        // `descriptor`, and holds finished (zero-init is not needed: WebGL
        // clears the buffer before the first frame is shown).
        let texture = unsafe {
            device.create_texture_from_hal::<wgpu::hal::api::Vulkan>(hal_texture, &descriptor)
        };
        Ok(Self {
            texture,
            width,
            height,
            fd,
            stride,
            offset,
            fourcc: DRM_FORMAT_ABGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
        })
    }
}

/// PCI vendor id of the window's Vulkan device (`0x1002` AMD, `0x8086` Intel,
/// `0x10de` NVIDIA), or `None` when the device is not Vulkan.
pub fn vulkan_vendor_id(device: &wgpu::Device) -> Option<u32> {
    // SAFETY: the guard only reads the physical device properties.
    let guard = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }?;
    let instance = guard.shared_instance().raw_instance().clone();
    let properties = unsafe { instance.get_physical_device_properties(guard.raw_physical_device()) };
    if properties.device_type == vk::PhysicalDeviceType::CPU {
        return None;
    }
    Some(properties.vendor_id)
}

/// Sets the process-wide GPU memory budget from the heaps of `device`.
pub(crate) fn configure_budget(device: &wgpu::Device) {
    // SAFETY: the guard only reads physical device properties.
    let Some(guard) = (unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }) else {
        return;
    };
    let instance = guard.shared_instance().raw_instance().clone();
    let physical = guard.raw_physical_device();
    let properties = unsafe { instance.get_physical_device_properties(physical) };
    let memory = unsafe { instance.get_physical_device_memory_properties(physical) };
    let heaps = &memory.memory_heaps[..memory.memory_heap_count as usize];
    let device_local: u64 = heaps
        .iter()
        .filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|heap| heap.size)
        .sum();
    let largest = heaps.iter().map(|heap| heap.size).max().unwrap_or(0);
    let integrated = properties.device_type == vk::PhysicalDeviceType::INTEGRATED_GPU;
    crate::memory_budget().configure_for_heaps(integrated, device_local, largest);
}
