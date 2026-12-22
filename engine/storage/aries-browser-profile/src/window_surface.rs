#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowSurfaceProfile {
    pub user_agent: &'static str,
    pub platform: &'static str,
    pub language: &'static str,
    pub hardware_concurrency: f64,
    pub max_touch_points: f64,
    pub inner_width: f64,
    pub inner_height: f64,
    pub device_pixel_ratio: f64,
    pub screen_width: f64,
    pub screen_height: f64,
    pub screen_avail_width: f64,
    pub screen_avail_height: f64,
    pub color_depth: f64,
    pub pixel_depth: f64,
    pub orientation_angle: f64,
    pub orientation_type: &'static str,
    pub visual_viewport_scale: f64,
}

/// Chromium-compatible product token exposed through `Browser.getVersion`.
///
/// Keep this token in the default user agent as well. CDP clients commonly use
/// `product` for Chromium feature detection, while Aries's own product
/// identity remains available through its binary/package metadata.
pub const DEFAULT_CDP_PRODUCT: &str = "Chrome/156.0.8078.74";
#[cfg(not(target_os = "linux"))]
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
/// On Linux the identity matches the host, so the user agent, Client Hints
/// and `navigator.platform` all agree. Sites flag a Windows identity coming
/// from a Linux network stack as automation.
#[cfg(target_os = "linux")]
pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.0.0 Safari/537.36";
/// The user agent is the plain Chrome string, without an extra product token,
/// so sites and bot checks treat Aries as a current Chromium-based browser.
/// The maker is still reported as `navigator.vendor`.
pub const DEFAULT_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";
#[cfg(not(target_os = "linux"))]
pub const DEFAULT_SEC_CH_UA_PLATFORM: &str = "\"Windows\"";
#[cfg(target_os = "linux")]
pub const DEFAULT_SEC_CH_UA_PLATFORM: &str = "\"Linux\"";
#[cfg(not(target_os = "linux"))]
pub const DEFAULT_SEC_CH_UA_PLATFORM_VERSION: &str = "\"19.0.0\"";
#[cfg(target_os = "linux")]
pub const DEFAULT_SEC_CH_UA_PLATFORM_VERSION: &str = "\"\"";
pub const DEFAULT_SEC_CH_UA_ARCH: &str = "\"x86\"";
pub const DEFAULT_SEC_CH_UA_BITNESS: &str = "\"64\"";
pub const DEFAULT_SEC_CH_UA_MODEL: &str = "\"\"";
pub const DEFAULT_SEC_CH_UA_WOW64: &str = "?0";
pub const DEFAULT_SEC_CH_UA_FORM_FACTORS: &str = "\"Desktop\"";
#[cfg(not(target_os = "linux"))]
pub const DEFAULT_NAVIGATOR_PLATFORM: &str = "Win32";
#[cfg(target_os = "linux")]
pub const DEFAULT_NAVIGATOR_PLATFORM: &str = "Linux x86_64";
pub const DEFAULT_NAVIGATOR_APP_CODE_NAME: &str = "Mozilla";
pub const DEFAULT_NAVIGATOR_APP_NAME: &str = "Netscape";
/// `navigator.vendor`: the maker of the browser (Chrome says "Google Inc.").
pub const DEFAULT_NAVIGATOR_VENDOR: &str = "Adrient Pvt Ltd";
pub const DEFAULT_NAVIGATOR_VENDOR_SUB: &str = "";
pub const DEFAULT_NAVIGATOR_PRODUCT: &str = "Gecko";
pub const DEFAULT_NAVIGATOR_PRODUCT_SUB: &str = "20030107";
pub const DEFAULT_NAVIGATOR_ONLINE: bool = true;
pub const DEFAULT_NAVIGATOR_WEBDRIVER: bool = false;
pub const DEFAULT_NAVIGATOR_PDF_VIEWER_ENABLED: bool = true;
pub const DEFAULT_NAVIGATOR_DEVICE_MEMORY: f64 = 8.0;
pub const DEFAULT_CONNECTION_TYPE: &str = "unknown";
pub const DEFAULT_CONNECTION_DOWNLINK_MAX: f64 = f64::INFINITY;
pub const DEFAULT_CONNECTION_EFFECTIVE_TYPE: &str = "4g";
pub const DEFAULT_CONNECTION_DOWNLINK: f64 = 10.0;
pub const DEFAULT_CONNECTION_RTT: f64 = 50.0;
pub const DEFAULT_CONNECTION_SAVE_DATA: bool = false;

pub const DEFAULT_WINDOW_SURFACE_PROFILE: WindowSurfaceProfile = WindowSurfaceProfile {
    user_agent: DEFAULT_USER_AGENT,
    platform: DEFAULT_NAVIGATOR_PLATFORM,
    language: "en-US",
    hardware_concurrency: 4.0,
    max_touch_points: 0.0,
    inner_width: 1920.0,
    inner_height: 1080.0,
    device_pixel_ratio: 1.0,
    // Keep the stable desktop profile internally consistent: inner viewport
    // should not exceed the reported screen bounds. This stays close to the
    // Chromium-derived Zhihu-clearing profile without carrying a textbook
    // `innerWidth > screen.width` fingerprint mismatch.
    screen_width: 1920.0,
    screen_height: 1080.0,
    screen_avail_width: 1920.0,
    screen_avail_height: 1080.0,
    color_depth: 24.0,
    pixel_depth: 24.0,
    orientation_angle: 0.0,
    orientation_type: "landscape-primary",
    visual_viewport_scale: 1.0,
};

/// Physical screen of the machine the browser runs on. The window host calls
/// [`set_host_display`] once it knows the real monitor; until then the profile
/// keeps the 1920x1080 defaults (headless runs have no monitor).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostDisplay {
    pub width: f64,
    pub height: f64,
    /// Screen minus panels and docks (`screen.availWidth/availHeight`).
    pub avail_width: f64,
    pub avail_height: f64,
    pub device_pixel_ratio: f64,
}

static HOST_DISPLAY: std::sync::Mutex<Option<HostDisplay>> = std::sync::Mutex::new(None);

/// Records the real display so `host_window_surface_profile` reports it.
/// Non-finite or non-positive sizes are ignored.
pub fn set_host_display(display: HostDisplay) {
    let sane = [
        display.width,
        display.height,
        display.avail_width,
        display.avail_height,
        display.device_pixel_ratio,
    ]
    .iter()
    .all(|value| value.is_finite() && *value > 0.0);
    if sane && let Ok(mut slot) = HOST_DISPLAY.lock() {
        *slot = Some(display);
    }
}

/// Logical CPU count, as Chrome's `navigator.hardwareConcurrency` reports it.
/// A fixed 4 on every machine is a bot-check tell, so use the real value.
pub fn host_hardware_concurrency() -> f64 {
    static VALUE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        std::thread::available_parallelism()
            .map(|count| count.get() as f64)
            .unwrap_or(DEFAULT_WINDOW_SURFACE_PROFILE.hardware_concurrency)
    })
}

/// Approximate `navigator.deviceMemory` in GiB, computed like Chromium's
/// ApproximatedDeviceMemory: physical RAM rounded up to a power of two and
/// clamped to 0.25..=8.
pub fn device_memory_from_total_kib(total_kib: u64) -> f64 {
    if total_kib == 0 {
        return DEFAULT_NAVIGATOR_DEVICE_MEMORY;
    }
    let total_mib = (total_kib / 1024).max(1);
    let rounded_mib = total_mib.next_power_of_two().clamp(256, 8192);
    rounded_mib as f64 / 1024.0
}

/// `navigator.deviceMemory` for this machine (Linux: `/proc/meminfo`; other
/// platforms keep the default until a probe is added).
pub fn host_device_memory_gb() -> f64 {
    static VALUE: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *VALUE.get_or_init(|| {
        #[cfg(target_os = "linux")]
        {
            if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
                let kib = text
                    .lines()
                    .find_map(|line| line.strip_prefix("MemTotal:"))
                    .and_then(|rest| rest.split_whitespace().next())
                    .and_then(|number| number.parse::<u64>().ok());
                if let Some(kib) = kib {
                    return device_memory_from_total_kib(kib);
                }
            }
        }
        DEFAULT_NAVIGATOR_DEVICE_MEMORY
    })
}

/// The window surface profile for this machine: the stable defaults with the
/// real CPU count and, once known, the real display. The surface consumers
/// should use this instead of `DEFAULT_WINDOW_SURFACE_PROFILE` for navigator
/// and screen values. Inner viewport size stays with the window.
pub fn host_window_surface_profile() -> WindowSurfaceProfile {
    let mut profile = DEFAULT_WINDOW_SURFACE_PROFILE;
    profile.hardware_concurrency = host_hardware_concurrency();
    if let Ok(slot) = HOST_DISPLAY.lock()
        && let Some(display) = *slot
    {
        profile.screen_width = display.width;
        profile.screen_height = display.height;
        profile.screen_avail_width = display.avail_width;
        profile.screen_avail_height = display.avail_height;
        profile.device_pixel_ratio = display.device_pixel_ratio;
    }
    profile
}

pub fn navigator_app_version(user_agent: &str) -> &str {
    user_agent.strip_prefix("Mozilla/").unwrap_or(user_agent)
}

pub fn chromium_major_version(user_agent: &str) -> Option<&str> {
    let (_, tail) = user_agent
        .split_once("HeadlessChrome/")
        .or_else(|| user_agent.split_once("Chrome/"))?;
    let major_end = tail.find('.').unwrap_or(tail.len());
    let major = &tail[..major_end];
    (!major.is_empty() && major.chars().all(|ch| ch.is_ascii_digit())).then_some(major)
}

pub fn chromium_full_version(user_agent: &str) -> Option<&str> {
    let (_, tail) = user_agent
        .split_once("HeadlessChrome/")
        .or_else(|| user_agent.split_once("Chrome/"))?;
    let version_end = tail
        .find(|character: char| character.is_ascii_whitespace())
        .unwrap_or(tail.len());
    let version = &tail[..version_end];
    let valid = !version.is_empty()
        && version.split('.').all(|component| {
            !component.is_empty() && component.chars().all(|ch| ch.is_ascii_digit())
        });
    if !valid {
        return None;
    }
    // The user agent string carries the reduced version (`156.0.0.0`). Chrome
    // reports the real build everywhere else (`Sec-CH-UA-Full-Version-List`,
    // `userAgentData`), so use the product build for the same major.
    if version.ends_with(".0.0.0")
        && chromium_major_version(user_agent) == chromium_major_version(DEFAULT_CDP_PRODUCT)
        && let Some(build) = DEFAULT_CDP_PRODUCT.strip_prefix("Chrome/")
    {
        return Some(build);
    }
    Some(version)
}

pub fn chromium_product_brand(user_agent: &str) -> Option<&'static str> {
    if user_agent.contains("HeadlessChrome/") {
        Some("HeadlessChrome")
    } else if user_agent.contains("Chrome/") {
        Some("Google Chrome")
    } else {
        None
    }
}

pub fn chromium_greased_brand_version(seed: usize) -> (String, String) {
    const GREASE_CHARS: [&str; 11] = [" ", "(", ":", "-", ".", "/", ")", ";", "=", "?", "_"];
    const GREASE_VERSIONS: [&str; 3] = ["8", "99", "24"];
    (
        format!(
            "Not{}A{}Brand",
            GREASE_CHARS[seed % GREASE_CHARS.len()],
            GREASE_CHARS[(seed + 1) % GREASE_CHARS.len()],
        ),
        GREASE_VERSIONS[seed % GREASE_VERSIONS.len()].to_owned(),
    )
}

pub fn chromium_brand_list_order(seed: usize, size: usize) -> Option<Vec<usize>> {
    match size {
        2 => Some(vec![seed % size, (seed + 1) % size]),
        3 => {
            const ORDERS: [[usize; 3]; 6] = [
                [0, 1, 2],
                [0, 2, 1],
                [1, 0, 2],
                [1, 2, 0],
                [2, 0, 1],
                [2, 1, 0],
            ];
            Some(ORDERS[seed % ORDERS.len()].to_vec())
        }
        4 => {
            const ORDERS: [[usize; 4]; 24] = [
                [0, 1, 2, 3],
                [0, 1, 3, 2],
                [0, 2, 1, 3],
                [0, 2, 3, 1],
                [0, 3, 1, 2],
                [0, 3, 2, 1],
                [1, 0, 2, 3],
                [1, 0, 3, 2],
                [1, 2, 0, 3],
                [1, 2, 3, 0],
                [1, 3, 0, 2],
                [1, 3, 2, 0],
                [2, 0, 1, 3],
                [2, 0, 3, 1],
                [2, 1, 0, 3],
                [2, 1, 3, 0],
                [2, 3, 0, 1],
                [2, 3, 1, 0],
                [3, 0, 1, 2],
                [3, 0, 2, 1],
                [3, 1, 0, 2],
                [3, 1, 2, 0],
                [3, 2, 0, 1],
                [3, 2, 1, 0],
            ];
            Some(ORDERS[seed % ORDERS.len()].to_vec())
        }
        _ => None,
    }
}

pub fn chromium_sec_ch_ua_value(user_agent: &str) -> Option<String> {
    chromium_ua_brand_versions(user_agent, false).map(format_sec_ch_ua_brand_versions)
}

pub fn chromium_sec_ch_ua_full_version_list_value(user_agent: &str) -> Option<String> {
    chromium_ua_brand_versions(user_agent, true).map(format_sec_ch_ua_brand_versions)
}

pub fn chromium_ua_brand_versions(
    user_agent: &str,
    full_versions: bool,
) -> Option<Vec<(String, String)>> {
    let ua_major = chromium_major_version(user_agent)?;
    let ua_full = chromium_full_version(user_agent)?;
    let seed = ua_major.parse::<usize>().ok()?;
    let (greased_brand, greased_version) = chromium_greased_brand_version(seed);
    let greased_version = if full_versions {
        format!("{greased_version}.0.0.0")
    } else {
        greased_version
    };
    let product_version = if full_versions { ua_full } else { ua_major };

    let mut brand_version_list = vec![
        (greased_brand, greased_version),
        ("Chromium".to_owned(), product_version.to_owned()),
    ];
    if let Some(brand) = chromium_product_brand(user_agent) {
        brand_version_list.push((brand.to_owned(), product_version.to_owned()));
    }

    let order = chromium_brand_list_order(seed, brand_version_list.len())?;
    let mut shuffled = vec![("".to_owned(), "".to_owned()); brand_version_list.len()];
    for (index, shuffled_index) in order.iter().copied().enumerate() {
        shuffled[shuffled_index] = brand_version_list[index].clone();
    }
    Some(shuffled)
}

fn format_sec_ch_ua_brand_versions(brand_versions: Vec<(String, String)>) -> String {
    brand_versions
        .into_iter()
        .map(|(brand, version)| format!("\"{brand}\";v=\"{version}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_window_surface_profile_matches_stable_aries_baseline() {
        assert_eq!(
            DEFAULT_WINDOW_SURFACE_PROFILE.user_agent,
            DEFAULT_USER_AGENT
        );
        assert_eq!(
            DEFAULT_WINDOW_SURFACE_PROFILE.platform,
            DEFAULT_NAVIGATOR_PLATFORM
        );
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.language, "en-US");
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.hardware_concurrency, 4.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.max_touch_points, 0.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.inner_width, 1920.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.inner_height, 1080.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.screen_width, 1920.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.screen_height, 1080.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.screen_avail_width, 1920.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.screen_avail_height, 1080.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.color_depth, 24.0);
        assert_eq!(DEFAULT_WINDOW_SURFACE_PROFILE.pixel_depth, 24.0);
        assert_eq!(
            DEFAULT_WINDOW_SURFACE_PROFILE.orientation_type,
            "landscape-primary"
        );
    }

    #[test]
    fn navigator_app_version_strips_mozilla_prefix() {
        assert_eq!(
            navigator_app_version(DEFAULT_USER_AGENT),
            DEFAULT_USER_AGENT.strip_prefix("Mozilla/").unwrap()
        );
        assert_eq!(navigator_app_version("CustomAgent/1.0"), "CustomAgent/1.0");
    }

    #[test]
    fn sec_ch_ua_value_matches_chromium_seeded_order_for_chrome() {
        assert_eq!(
            chromium_sec_ch_ua_value(DEFAULT_USER_AGENT).as_deref(),
            Some("\"Not:A-Brand\";v=\"8\", \"Chromium\";v=\"156\", \"Google Chrome\";v=\"156\"")
        );
        assert_eq!(
            chromium_sec_ch_ua_value("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/156.0.8078.74 Safari/537.36").as_deref(),
            Some("\"Not:A-Brand\";v=\"8\", \"Chromium\";v=\"156\", \"Google Chrome\";v=\"156\"")
        );
    }

    #[test]
    fn sec_ch_ua_full_version_list_uses_the_same_brand_order() {
        assert_eq!(
            chromium_sec_ch_ua_full_version_list_value(DEFAULT_USER_AGENT).as_deref(),
            Some(
                "\"Not:A-Brand\";v=\"8.0.0.0\", \"Chromium\";v=\"156.0.8078.74\", \"Google Chrome\";v=\"156.0.8078.74\""
            )
        );
        assert_eq!(
            chromium_full_version(DEFAULT_USER_AGENT),
            Some("156.0.8078.74")
        );
    }

    #[test]
    fn sec_ch_ua_value_matches_chromium_seeded_order_for_headless() {
        let user_agent = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) HeadlessChrome/145.0.0.0 Safari/537.36";
        assert_eq!(
            chromium_sec_ch_ua_value(user_agent).as_deref(),
            Some("\"Not:A-Brand\";v=\"99\", \"HeadlessChrome\";v=\"145\", \"Chromium\";v=\"145\"")
        );
    }

    #[test]
    fn chromium_major_version_prefers_headless_prefix_without_dead_fallback() {
        assert_eq!(
            chromium_major_version(
                "Mozilla/5.0 HeadlessChrome/145.0.0.0 Safari/537.36 Chrome/999.0.0.0"
            ),
            Some("145")
        );
        assert_eq!(chromium_major_version(DEFAULT_USER_AGENT), Some("156"));
        assert_eq!(
            chromium_major_version(DEFAULT_CDP_PRODUCT),
            chromium_major_version(DEFAULT_USER_AGENT),
            "CDP product and default user agent must advertise the same Chromium compatibility version"
        );
        assert_eq!(chromium_major_version("Mozilla/5.0 Safari/537.36"), None);
    }

    #[test]
    fn device_memory_matches_chromium_buckets() {
        assert_eq!(device_memory_from_total_kib(0), DEFAULT_NAVIGATOR_DEVICE_MEMORY);
        // 15.5 GiB machine reports the 8 GiB cap, a 3.8 GiB one reports 4.
        assert_eq!(device_memory_from_total_kib(16_250_000), 8.0);
        assert_eq!(device_memory_from_total_kib(3_900_000), 4.0);
        assert_eq!(device_memory_from_total_kib(500_000), 0.5);
        assert_eq!(device_memory_from_total_kib(1_000), 0.25);
    }

    #[test]
    fn host_profile_uses_real_cpu_count_and_keeps_identity() {
        let profile = host_window_surface_profile();
        assert!(profile.hardware_concurrency >= 1.0);
        assert_eq!(profile.user_agent, DEFAULT_USER_AGENT);
        assert!(!profile.user_agent.contains("Aries"));
    }
}
