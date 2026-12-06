use crate::utils::XDG_CONFIG_HOME;
use serde::Deserialize;
use std::io::Read;
use std::path::PathBuf;
use std::sync::LazyLock;
use zbus::OwnedVariant;

const DEFAULT_COLOR_NAME: &str = "default";
const DARK_COLOR_NAME: &str = "dark";
#[allow(unused)]
const LIGHT_COLOR_NAME: &str = "light";

const DEFAULT_ACCENT_COLLOR: &str = "#ffffff";

const DEFAULT_CONTRAST: &str = "default";
const HIGHER_CONTRAST: &str = "higher";

const DEFAULT_REDUCED_MOTION: &str = "default";
const REDUCED_REDUCED_MOTION: &str = "reduced";
const DEFAULT_BACKGROUND_PERMISSION: &str = "ask";

const INTERFACE_KEYS: &[&str] = &[
    "font-name",
    "document-font-name",
    "monospace-font-name",
    "font-antialiasing",
    "font-hinting",
    "font-rgba-order",
    "font-rendering",
    "text-scaling-factor",
    "icon-theme",
    "cursor-theme",
    "cursor-size",
    "gtk-theme",
    "gtk-enable-primary-paste",
];

#[derive(Deserialize, Default, PartialEq, Debug, Clone)]
pub struct InterfaceConfig {
    pub font_name: Option<String>,
    pub document_font_name: Option<String>,
    pub monospace_font_name: Option<String>,
    pub font_antialiasing: Option<String>,
    pub font_hinting: Option<String>,
    pub font_rgba_order: Option<String>,
    pub font_rendering: Option<String>,
    pub text_scaling_factor: Option<f64>,
    pub icon_theme: Option<String>,
    pub cursor_theme: Option<String>,
    pub cursor_size: Option<i32>,
    pub gtk_theme: Option<String>,
    pub gtk_enable_primary_paste: Option<bool>,
}

impl InterfaceConfig {
    pub fn get(&self, key: &str) -> Option<OwnedVariant> {
        let str_variant = |s: &Option<String>| {
            s.as_ref()
                .map(|v| OwnedVariant::try_from(zbus::Variant::from(v.as_str())).unwrap())
        };
        match key {
            "font-name" => str_variant(&self.font_name),
            "document-font-name" => str_variant(&self.document_font_name),
            "monospace-font-name" => str_variant(&self.monospace_font_name),
            "font-antialiasing" => str_variant(&self.font_antialiasing),
            "font-hinting" => str_variant(&self.font_hinting),
            "font-rgba-order" => str_variant(&self.font_rgba_order),
            "font-rendering" => str_variant(&self.font_rendering),
            "text-scaling-factor" => self.text_scaling_factor.map(OwnedVariant::from),
            "icon-theme" => str_variant(&self.icon_theme),
            "cursor-theme" => str_variant(&self.cursor_theme),
            "cursor-size" => self.cursor_size.map(OwnedVariant::from),
            "gtk-theme" => str_variant(&self.gtk_theme),
            "gtk-enable-primary-paste" => self.gtk_enable_primary_paste.map(OwnedVariant::from),
            _ => None,
        }
    }

    pub fn entries(&self) -> Vec<(&'static str, OwnedVariant)> {
        INTERFACE_KEYS
            .iter()
            .filter_map(|&k| self.get(k).map(|v| (k, v)))
            .collect()
    }
}

#[derive(Deserialize, PartialEq, Debug)]
pub struct SettingsConfig {
    pub color_scheme: String,
    pub accent_color: String,
    pub contrast: String,
    pub reduced_motion: String,
    pub screenshot_permission_check: bool,
    pub remote_permission_check: bool,
    pub background_permission_default: String,
    pub usb_permission_check: bool,
    pub interface: InterfaceConfig,
}

#[derive(Deserialize, PartialEq, Debug)]
struct SettingsConfigRead {
    pub color_scheme: Option<String>,
    pub accent_color: Option<String>,
    pub contrast: Option<String>,
    pub reduced_motion: Option<String>,
    pub screenshot_permission_check: Option<bool>,
    // when it is set as false, will stop popping dialog if possible
    // This means only one screen
    pub remote_permission_check: Option<bool>,
    pub background_permission_default: Option<String>,
    pub usb_permission_check: Option<bool>,
    pub interface: Option<InterfaceConfig>,
}

impl From<SettingsConfigRead> for SettingsConfig {
    fn from(value: SettingsConfigRead) -> Self {
        Self {
            color_scheme: value.color_scheme.unwrap_or(DEFAULT_COLOR_NAME.to_string()),
            accent_color: value
                .accent_color
                .unwrap_or(DEFAULT_ACCENT_COLLOR.to_string()),
            contrast: value.contrast.unwrap_or(DEFAULT_CONTRAST.to_string()),
            reduced_motion: value
                .reduced_motion
                .unwrap_or(DEFAULT_REDUCED_MOTION.to_string()),
            screenshot_permission_check: value.screenshot_permission_check.unwrap_or(true),
            remote_permission_check: value.remote_permission_check.unwrap_or(true),
            background_permission_default: match value
                .background_permission_default
                .unwrap_or(DEFAULT_BACKGROUND_PERMISSION.to_string())
                .as_str()
            {
                "allow" => "allow".to_string(),
                "deny" => "deny".to_string(),
                _ => DEFAULT_BACKGROUND_PERMISSION.to_string(),
            },
            usb_permission_check: value.usb_permission_check.unwrap_or(true),
            interface: value.interface.unwrap_or_default(),
        }
    }
}

impl SettingsConfig {
    pub fn prefers_dark(&self) -> bool {
        self.color_scheme == DARK_COLOR_NAME
    }

    pub fn get_color_scheme(&self) -> u32 {
        match self.color_scheme.as_str() {
            DEFAULT_COLOR_NAME => super::DEFAULT_COLOR,
            DARK_COLOR_NAME => super::DARK_COLOR,
            _ => super::LIGHT_COLOR,
        }
    }
    pub fn get_accent_color(&self) -> [f64; 3] {
        let color = csscolorparser::parse(&self.accent_color)
            .map(|color| color.to_rgba8())
            .unwrap_or(
                csscolorparser::parse(DEFAULT_ACCENT_COLLOR)
                    .unwrap()
                    .to_rgba8(),
            );
        [
            color[0] as f64 / 256.0,
            color[1] as f64 / 256.0,
            color[2] as f64 / 256.0,
        ]
    }
    pub fn get_contrast(&self) -> u32 {
        match self.contrast.as_str() {
            DEFAULT_CONTRAST => super::DEFAULT_CONTRAST,
            HIGHER_CONTRAST => super::HIGHER_CONTRAST,
            _ => super::DEFAULT_CONTRAST,
        }
    }
    pub fn get_reduced_motion(&self) -> u32 {
        match self.reduced_motion.as_str() {
            DEFAULT_REDUCED_MOTION => super::DEFAULT_REDUCED_MOTION,
            REDUCED_REDUCED_MOTION => super::REDUCED_REDUCED_MOTION,
            _ => super::DEFAULT_REDUCED_MOTION,
        }
    }
}

impl Default for SettingsConfig {
    fn default() -> Self {
        SettingsConfig {
            color_scheme: DEFAULT_COLOR_NAME.to_string(),
            accent_color: DEFAULT_ACCENT_COLLOR.to_string(),
            contrast: DEFAULT_CONTRAST.to_string(),
            reduced_motion: DEFAULT_REDUCED_MOTION.to_string(),
            screenshot_permission_check: true,
            remote_permission_check: true,
            background_permission_default: DEFAULT_BACKGROUND_PERMISSION.to_string(),
            usb_permission_check: true,
            interface: InterfaceConfig::default(),
        }
    }
}

const PORTAL_CONFIG_FILE_NAME: &str = "config.toml";
const PORTAL_CONFIG_DIR_NAME: &str = "xdg-desktop-portal-luminous";

pub static XDG_CONFIG_HOME_DIR: LazyLock<Option<PathBuf>> =
    LazyLock::new(|| Some(XDG_CONFIG_HOME.clone()?.join(PORTAL_CONFIG_DIR_NAME)));

pub static XDG_CONFIG_HOME_FILE: LazyLock<Option<PathBuf>> =
    LazyLock::new(|| Some(XDG_CONFIG_HOME_DIR.clone()?.join(PORTAL_CONFIG_FILE_NAME)));

pub static PORTAL_ETC_CONFIG_FILE: LazyLock<PathBuf> = LazyLock::new(|| {
    PathBuf::from("/etc")
        .join("xdg")
        .join(PORTAL_CONFIG_DIR_NAME)
        .join(PORTAL_CONFIG_FILE_NAME)
});

pub static PORTAL_CONFIG_FILE: LazyLock<PathBuf> = LazyLock::new(|| {
    if let Some(config_file) = XDG_CONFIG_HOME_FILE.clone()
        && config_file.exists()
    {
        return config_file;
    }
    PORTAL_ETC_CONFIG_FILE.clone()
});

impl SettingsConfig {
    pub fn config_from_file() -> Self {
        let Ok(mut file) = std::fs::OpenOptions::new()
            .read(true)
            .open(&*PORTAL_CONFIG_FILE)
        else {
            return Self::default();
        };
        let mut buf = String::new();
        if file.read_to_string(&mut buf).is_err() {
            return Self::default();
        };
        let Ok(file_config) = toml::from_str::<SettingsConfigRead>(&buf) else {
            return Self::default();
        };
        file_config.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_without_interface_is_empty() {
        let parsed: SettingsConfig = toml::from_str::<SettingsConfigRead>(
            r#"
            color_scheme = "dark"
            "#,
        )
        .unwrap()
        .into();

        assert!(parsed.interface.entries().is_empty());
        assert!(parsed.interface.get("font-name").is_none());
    }

    #[test]
    fn parse_with_interface_preserves_dbus_types() {
        let parsed: SettingsConfig = toml::from_str::<SettingsConfigRead>(
            r#"
            color_scheme = "dark"

            [interface]
            font_name = "Atkinson Hyperlegible Next 12"
            document_font_name = "Lora 11"
            monospace_font_name = "Cascadia Mono PL 11"
            font_antialiasing = "grayscale"
            font_hinting = "slight"
            font_rgba_order = "rgb"
            font_rendering = "automatic"
            text_scaling_factor = 1.25
            icon_theme = "oxygen"
            cursor_theme = "shiina-mayuri-cursor"
            cursor_size = 32
            gtk_theme = "Adwaita"
            gtk_enable_primary_paste = false
            "#,
        )
        .unwrap()
        .into();

        assert_eq!(parsed.interface.entries().len(), 13);

        let font = parsed.interface.get("font-name").unwrap();
        assert_eq!(font.value_signature().to_string(), "s");
        assert_eq!(
            String::try_from(font).unwrap(),
            "Atkinson Hyperlegible Next 12"
        );

        let scale = parsed.interface.get("text-scaling-factor").unwrap();
        assert_eq!(scale.value_signature().to_string(), "d");
        assert_eq!(f64::try_from(scale).unwrap(), 1.25);

        let cursor_size = parsed.interface.get("cursor-size").unwrap();
        assert_eq!(cursor_size.value_signature().to_string(), "i");
        assert_eq!(i32::try_from(cursor_size).unwrap(), 32);

        let primary_paste = parsed.interface.get("gtk-enable-primary-paste").unwrap();
        assert_eq!(primary_paste.value_signature().to_string(), "b");
        assert!(!bool::try_from(primary_paste).unwrap());

        assert!(parsed.interface.get("unknown-key").is_none());
    }
}
