use std::io::Cursor;

use serde::{Deserialize, Serialize};

use crate::{IpaError, Result};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub bundle_id: Option<String>,
    pub bundle_name: Option<String>,
    pub executable: Option<String>,
    pub short_version: Option<String>,
    pub build_version: Option<String>,
    pub minimum_os_version: Option<String>,
    pub sdk_name: Option<String>,
    pub platform_version: Option<String>,
    pub required_capabilities: Vec<String>,
    pub supports_iphone: bool,
    pub supports_ipad: bool,
}

fn clean(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() || t.len() > 256 || t.chars().any(|c| c.is_control()) {
        None
    } else {
        Some(t.to_owned())
    }
}

pub fn parse_info_plist(bytes: &[u8]) -> Result<AppInfo> {
    let value = plist::Value::from_reader(Cursor::new(bytes))
        .map_err(|e| IpaError::Plist(e.to_string()))?;
    let dict = value
        .as_dictionary()
        .ok_or_else(|| IpaError::Plist("root is not a dictionary".into()))?;
    let get_s = |k: &str| dict.get(k).and_then(|v| v.as_string()).and_then(clean);
    let caps = dict
        .get("UIRequiredDeviceCapabilities")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_string().and_then(clean))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let mut supports_iphone = false;
    let mut supports_ipad = false;
    if let Some(arr) = dict.get("UIDeviceFamily").and_then(|v| v.as_array()) {
        for v in arr {
            match v.as_signed_integer() {
                Some(1) => supports_iphone = true,
                Some(2) => supports_ipad = true,
                _ => {}
            }
        }
    }
    Ok(AppInfo {
        bundle_id: get_s("CFBundleIdentifier"),
        bundle_name: get_s("CFBundleName"),
        executable: get_s("CFBundleExecutable"),
        short_version: get_s("CFBundleShortVersionString"),
        build_version: get_s("CFBundleVersion"),
        minimum_os_version: get_s("MinimumOSVersion"),
        sdk_name: get_s("DTSDKName"),
        platform_version: get_s("DTPlatformVersion"),
        required_capabilities: caps,
        supports_iphone,
        supports_ipad,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xml_and_binary_plist() {
        let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.example.demo</string>
<key>CFBundleExecutable</key><string>Demo</string>
<key>CFBundleShortVersionString</key><string>1.2.3</string>
<key>MinimumOSVersion</key><string>14.0</string>
<key>DTSDKName</key><string>iphoneos26.2</string>
<key>UIRequiredDeviceCapabilities</key><array><string>arm64</string></array>
<key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
</dict></plist>"#;
        let a = parse_info_plist(xml).unwrap();
        assert_eq!(a.bundle_id.as_deref(), Some("com.example.demo"));
        assert_eq!(a.minimum_os_version.as_deref(), Some("14.0"));
        assert_eq!(a.required_capabilities, vec!["arm64"]);
        assert!(a.supports_iphone && a.supports_ipad);

        let v = plist::Value::from_reader(Cursor::new(xml)).unwrap();
        let mut bin = Vec::new();
        v.to_writer_binary(&mut bin).unwrap();
        let b = parse_info_plist(&bin).unwrap();
        assert_eq!(a, b);
        assert!(parse_info_plist(b"not a plist").is_err());
    }
}
