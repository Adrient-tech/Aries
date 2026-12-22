//! Which GPU a Vulkan device is, so memory shared with another driver (EGL/GL)
//! is only exchanged between the same device and the same driver build.
//!
//! The Vulkan side reads `VkPhysicalDeviceIDProperties` (device UUID and
//! driver UUID) and, when the driver has `VK_EXT_physical_device_drm`, the DRM
//! render node. The GL side (`aries-webgl`) reads the same two UUIDs through
//! `GL_EXT_memory_object`, and the render node of its EGL device. A vendor name
//! says nothing about which of two GPUs of one vendor, or which driver build.

use ash::vk;

/// Identity of one Vulkan physical device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuIdentity {
    pub device_uuid: [u8; 16],
    pub driver_uuid: [u8; 16],
    /// `(major, minor)` of the DRM render node, when the driver reports it.
    pub render_node: Option<(u32, u32)>,
}

impl GpuIdentity {
    /// True when a GL driver that reports these UUIDs is this device and this
    /// driver build.
    pub fn matches_uuids(&self, device_uuid: [u8; 16], driver_uuid: [u8; 16]) -> bool {
        self.device_uuid == device_uuid && self.driver_uuid == driver_uuid
    }

    /// True when an EGL device whose render node is `node` is this device.
    pub fn matches_render_node(&self, node: (u32, u32)) -> bool {
        self.render_node == Some(node)
    }
}

/// Identity of the window's Vulkan device. `None` when the device is not
/// Vulkan or is a software renderer (nothing can share memory with it).
pub fn vulkan_identity(device: &wgpu::Device) -> Option<GpuIdentity> {
    // SAFETY: the guard only reads physical device properties.
    let guard = unsafe { device.as_hal::<wgpu::hal::api::Vulkan>() }?;
    let instance = guard.shared_instance().raw_instance().clone();
    let physical = guard.raw_physical_device();
    // SAFETY: `physical` belongs to `instance`.
    let basic = unsafe { instance.get_physical_device_properties(physical) };
    if basic.device_type == vk::PhysicalDeviceType::CPU {
        return None;
    }
    let has_drm = unsafe { instance.enumerate_device_extension_properties(physical) }
        .map(|extensions| {
            extensions.iter().any(|extension| {
                extension.extension_name_as_c_str().is_ok_and(|name| name == ash::ext::physical_device_drm::NAME)
            })
        })
        .unwrap_or(false);
    let mut id = vk::PhysicalDeviceIDProperties::default();
    let mut drm = vk::PhysicalDeviceDrmPropertiesEXT::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut id);
    if has_drm {
        properties = properties.push_next(&mut drm);
    }
    // SAFETY: the chain holds only structures this device reports.
    unsafe { instance.get_physical_device_properties2(physical, &mut properties) };
    let render_node = (has_drm && drm.has_render == vk::TRUE)
        .then(|| (drm.render_major.max(0) as u32, drm.render_minor.max(0) as u32));
    Some(GpuIdentity { device_uuid: id.device_uuid, driver_uuid: id.driver_uuid, render_node })
}
