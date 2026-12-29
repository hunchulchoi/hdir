//! `[plugins]` of `config.toml`.

use minisign_verify::PublicKey;

use super::drawable;

/// A registry besides the one of hdir. Nothing is fetched from it yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    pub name: String,
    pub url: String,
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginsConfig {
    /// Look at the registry by itself: once a day, and when the window opens.
    pub check_updates: bool,
    pub registries: Vec<Registry>,
}

impl Default for PluginsConfig {
    fn default() -> Self {
        PluginsConfig {
            check_updates: true,
            registries: Vec::new(),
        }
    }
}

/// Read `[plugins]`; a wrong type or an unknown key is a warning and the
/// default stays.
pub fn resolve_plugins(v: Option<&toml::Value>) -> (PluginsConfig, Vec<String>) {
    let mut out = PluginsConfig::default();
    let mut warnings = Vec::new();
    let Some(v) = v else {
        return (out, warnings);
    };
    let Some(table) = v.as_table() else {
        warnings.push(crate::tr!(
            "config: plugins는 [plugins] 표여야 함, 무시",
            "config: plugins must be a [plugins] table, ignored"
        ));
        return (out, warnings);
    };
    for (key, val) in table {
        match key.as_str() {
            "check_updates" => match val.as_bool() {
                Some(b) => out.check_updates = b,
                None => warnings.push(crate::tr!(
                    "config: [plugins] check_updates는 true/false여야 함, 무시",
                    "config: [plugins] check_updates must be true or false, ignored"
                )),
            },
            "registries" => match val.as_array() {
                Some(rows) => {
                    for (i, row) in rows.iter().enumerate() {
                        let n = i + 1;
                        match registry(row) {
                            Some(r) => out.registries.push(r),
                            None => warnings.push(crate::tr!(
                                "config: [plugins] registries의 {n}번째를 무시: name, https:// url, minisign 공개 키(key)만 있어야 함",
                                "config: [plugins] registries: entry {n} ignored: it takes a name, an https:// url and a minisign public key"
                            )),
                        }
                    }
                }
                None => warnings.push(crate::tr!(
                    "config: [plugins] registries는 배열이어야 함, 무시",
                    "config: [plugins] registries must be an array, ignored"
                )),
            },
            other => warnings.push(crate::tr!(
                "config: [plugins]의 알 수 없는 키 '{other}' 무시",
                "config: ignoring unknown [plugins] key '{other}'"
            )),
        }
    }
    (out, warnings)
}

fn registry(v: &toml::Value) -> Option<Registry> {
    let table = v.as_table()?;
    if table.len() != 3 {
        return None;
    }
    let text = |key: &str| table.get(key)?.as_str();
    let name = drawable(text("name")?);
    let url = text("url")?;
    let key = text("key")?;
    let https = url
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control());
    (!name.is_empty() && https && PublicKey::from_base64(key).is_ok()).then(|| Registry {
        name,
        url: url.to_string(),
        key: key.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "RWRI5EsPnRz3BG7wWrKBQ5RRZrEmVWIk4G9F8WaWxHce1gyOtEzsPiR0";

    fn read(text: &str) -> (PluginsConfig, Vec<String>) {
        let table: toml::Table = toml::from_str(text).unwrap();
        resolve_plugins(table.get("plugins"))
    }

    #[test]
    fn the_defaults_check_and_have_no_other_registry() {
        assert_eq!(read(""), (PluginsConfig::default(), Vec::new()));
        assert!(PluginsConfig::default().check_updates);
        let (c, w) = read("[plugins]\ncheck_updates = false\n");
        assert!(!c.check_updates && w.is_empty(), "{w:?}");
    }

    #[test]
    fn a_registry_needs_a_name_an_https_url_and_a_minisign_key() {
        let good =
            format!("{{ name = \"사내\", url = \"https://git.example.com/p\", key = \"{KEY}\" }}");
        let (c, w) = read(&format!("[plugins]\nregistries = [{good}]\n"));
        assert!(w.is_empty(), "{w:?}");
        assert_eq!(c.registries.len(), 1);
        assert_eq!(c.registries[0].name, "사내");
        for bad in [
            format!("{{ name = \"a\", url = \"http://example.com\", key = \"{KEY}\" }}"),
            "{ name = \"a\", url = \"https://example.com\", key = \"nope\" }".into(),
            "{ name = \"a\", url = \"https://example.com\" }".into(),
            format!("{{ url = \"https://example.com\", key = \"{KEY}\" }}"),
            format!("{{ name = \"a\", url = \"https://example.com\", key = \"{KEY}\", more = 1 }}"),
            "3".into(),
        ] {
            let (c, w) = read(&format!("[plugins]\nregistries = [{bad}]\n"));
            assert!(c.registries.is_empty(), "{bad}");
            assert_eq!(w.len(), 1, "{bad}: {w:?}");
        }
    }

    #[test]
    fn wrong_types_and_unknown_keys_warn_and_keep_the_default() {
        for text in [
            "plugins = 3\n",
            "[plugins]\ncheck_updates = \"no\"\n",
            "[plugins]\nregistries = 3\n",
            "[plugins]\nsurprise = true\n",
        ] {
            let (c, w) = read(text);
            assert_eq!(c, PluginsConfig::default(), "{text}");
            assert_eq!(w.len(), 1, "{text}: {w:?}");
        }
    }

    #[test]
    fn a_control_character_in_a_name_is_not_kept() {
        let (c, _) = read(&format!(
            "[[plugins.registries]]\nname = \"a\\u001b[31m\\u202eb\"\nurl = \"https://e.com\"\nkey = \"{KEY}\"\n"
        ));
        assert_eq!(c.registries[0].name, "ab");
    }
}
