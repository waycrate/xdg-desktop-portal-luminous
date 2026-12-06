mod config;
mod white_list;
use tokio::sync::Mutex;
use zbus::{fdo, interface, object_server::SignalEmitter};

use zbus::{OwnedVariant, Type, Variant};

const DEFAULT_COLOR: u32 = 0;
const DARK_COLOR: u32 = 1;
const LIGHT_COLOR: u32 = 2;

const DEFAULT_CONTRAST: u32 = 0;
const HIGHER_CONTRAST: u32 = 1;

const DEFAULT_REDUCED_MOTION: u32 = 0;
const REDUCED_REDUCED_MOTION: u32 = 1;

const APPEARANCE: &str = "org.freedesktop.appearance";
pub(crate) const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
const COLOR_SCHEME: &str = "color-scheme";
const ACCENT_COLOR: &str = "accent-color";
const CONTRAST: &str = "contrast";
const REDUCED_MOTION: &str = "reduced-motion";

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::LazyLock;

pub use self::config::SettingsConfig;
pub use self::config::XDG_CONFIG_HOME_DIR;
pub use self::white_list::WHITE_LIST_MAINTAINER;

pub static SETTING_CONFIG: LazyLock<Arc<Mutex<SettingsConfig>>> =
    LazyLock::new(|| Arc::new(Mutex::new(SettingsConfig::config_from_file())));

#[derive(Clone, Copy, PartialEq, Type, OwnedVariant, Variant)]
pub struct AccentColor {
    red: f64,
    green: f64,
    blue: f64,
}

impl AccentColor {
    pub fn new(rgb: [f64; 3]) -> Self {
        Self {
            red: rgb[0],
            green: rgb[1],
            blue: rgb[2],
        }
    }
}

fn glob_matches(pattern: &str, text: &str) -> bool {
    let mut parts = pattern.split('*');
    let Some(first) = parts.next() else {
        return pattern == text;
    };
    let Some(mut rest) = text.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    rest.ends_with(last)
}

fn namespace_matches(namespace: &str, patterns: &[&str]) -> bool {
    patterns.is_empty()
        || patterns
            .iter()
            .any(|&p| p.is_empty() || p == "*" || glob_matches(p, namespace))
}

#[derive(Debug)]
pub struct SettingsBackend;

#[interface(name = "org.freedesktop.impl.portal.Settings")]
impl SettingsBackend {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    async fn read(&self, namespace: String, key: String) -> fdo::Result<OwnedVariant> {
        let config = SETTING_CONFIG.lock().await;
        match namespace.as_str() {
            APPEARANCE => match key.as_str() {
                COLOR_SCHEME => Ok(OwnedVariant::from(config.get_color_scheme())),
                ACCENT_COLOR => Ok(AccentColor::new(config.get_accent_color())
                    .try_into()
                    .unwrap()),
                CONTRAST => Ok(OwnedVariant::from(config.get_contrast())),
                REDUCED_MOTION => Ok(OwnedVariant::from(config.get_reduced_motion())),
                _ => Err(zbus::fdo::Error::Failed("No such key".to_string())),
            },
            GNOME_INTERFACE => config
                .interface
                .get(&key)
                .ok_or_else(|| zbus::fdo::Error::Failed("No such key".to_string())),
            _ => Err(zbus::fdo::Error::Failed("No such namespace".to_string())),
        }
    }

    async fn read_all(
        &self,
        namespaces: Vec<&str>,
    ) -> fdo::Result<HashMap<String, HashMap<String, OwnedVariant>>> {
        let mut output = HashMap::<String, HashMap<String, OwnedVariant>>::new();
        let config = SETTING_CONFIG.lock().await;
        if namespace_matches(APPEARANCE, &namespaces) {
            let mut appearance = HashMap::<String, OwnedVariant>::new();
            appearance.insert(COLOR_SCHEME.to_string(), config.get_color_scheme().into());
            appearance.insert(
                ACCENT_COLOR.to_string(),
                OwnedVariant::try_from(AccentColor::new(config.get_accent_color())).unwrap(),
            );
            appearance.insert(CONTRAST.to_string(), config.get_contrast().into());
            appearance.insert(
                REDUCED_MOTION.to_string(),
                config.get_reduced_motion().into(),
            );
            output.insert(APPEARANCE.to_string(), appearance);
        }
        if namespace_matches(GNOME_INTERFACE, &namespaces) {
            let interface: HashMap<String, OwnedVariant> = config
                .interface
                .entries()
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect();
            if !interface.is_empty() {
                output.insert(GNOME_INTERFACE.to_string(), interface);
            }
        }
        Ok(output)
    }

    #[zbus(signal)]
    pub async fn setting_changed(
        ctxt: &SignalEmitter<'_>,
        namespace: String,
        key: String,
        value: OwnedVariant,
    ) -> zbus::Result<()>;
    // add code here
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_all_namespace_glob_matching() {
        assert!(namespace_matches(APPEARANCE, &[]));
        assert!(namespace_matches(GNOME_INTERFACE, &[]));

        assert!(namespace_matches(APPEARANCE, &[""]));
        assert!(namespace_matches(GNOME_INTERFACE, &["*"]));

        assert!(namespace_matches(GNOME_INTERFACE, &["org.gnome.*"]));
        assert!(!namespace_matches(APPEARANCE, &["org.gnome.*"]));

        assert!(namespace_matches(
            GNOME_INTERFACE,
            &["org.gnome.desktop.interface"]
        ));
        assert!(namespace_matches(
            APPEARANCE,
            &["org.freedesktop.appearance"]
        ));

        assert!(!namespace_matches(APPEARANCE, &["org.kde.*"]));
        assert!(!namespace_matches(GNOME_INTERFACE, &["org.kde.*"]));
    }
}
