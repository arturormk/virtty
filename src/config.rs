//! The configuration file: reading it and catching mistakes early.

use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use indexmap::IndexMap;
use serde::Deserialize;

use crate::action;

/// Placeholders that virtty fills in itself.
pub const BUILT_IN: [&str; 5] = ["name", "uuid", "ip", "mac", "uri"];
/// Keys that actions cannot use.
const RESERVED_KEYS: &str = "sxrXvcaR/?qjk";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub uri: Option<String>,
    pub default_action: Option<String>,
    pub before_viewer: Vec<String>,
    viewer_screen: Option<String>,
    auto_scan: Option<bool>,
    vars: BTreeMap<String, String>,
    pub actions: IndexMap<String, Action>,
    vm: Vec<VmRule>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Action {
    pub label: String,
    pub run: Vec<String>,
    pub key: Option<char>,
    when: Option<When>,
    #[serde(default)]
    pub mode: Mode,
    #[serde(default)]
    pub confirm: bool,
    /// Wait for Enter afterwards. If not set, only when the program failed.
    pub pause: Option<bool>,
    /// Wait until the VM accepts connections on this port.
    pub wait_port: Option<u16>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum When {
    Running,
    Stopped,
    Any,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Takes over the terminal.
    #[default]
    Terminal,
    /// Runs unseen while virtty stays up.
    Background,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct VmRule {
    #[serde(rename = "match")]
    pattern: String,
    #[serde(default)]
    vars: BTreeMap<String, String>,
    viewer_screen: Option<String>,
}

impl Action {
    pub fn needs_ip(&self) -> bool {
        self.wait_port.is_some()
            || self
                .run
                .iter()
                .any(|arg| action::placeholders(arg).contains(&"ip"))
    }

    pub fn when(&self) -> When {
        self.when.unwrap_or(if self.needs_ip() {
            When::Running
        } else {
            When::Any
        })
    }
}

impl Config {
    /// Reads `path`, or the usual file if there is one.
    pub fn load(path: Option<PathBuf>) -> Result<Self> {
        let required = path.is_some();
        let Some(path) = path.or_else(default_path) else {
            return Ok(Self::default());
        };
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| format!("in {}", path.display())),
            Err(error) if error.kind() == io::ErrorKind::NotFound && !required => {
                Ok(Self::default())
            }
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let config: Self = toml::from_str(text)?;
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<()> {
        let mut known: BTreeSet<&str> = BUILT_IN.into();
        for name in self
            .vars
            .keys()
            .chain(self.vm.iter().flat_map(|rule| rule.vars.keys()))
        {
            ensure!(
                !BUILT_IN.contains(&name.as_str()),
                "{{{name}}} is built in and cannot be set in vars"
            );
            known.insert(name);
        }
        let check_command = |what: &str, args: &[String]| {
            for name in args.iter().flat_map(|arg| action::placeholders(arg)) {
                ensure!(
                    known.contains(name),
                    "{what}: unknown placeholder {{{name}}} (for literal text, write {{{{{name}}}}})"
                );
            }
            Ok(())
        };

        check_command("before_viewer", &self.before_viewer)?;
        ensure!(
            !self
                .before_viewer
                .iter()
                .any(|arg| action::placeholders(arg).contains(&"ip")),
            "before_viewer cannot use {{ip}}: the VM may not have one yet"
        );

        let mut keys = BTreeMap::new();
        for (id, action) in &self.actions {
            let what = format!("actions.{id}");
            ensure!(!action.run.is_empty(), "{what}: run is empty");
            check_command(&what, &action.run)?;
            ensure!(
                !(action.needs_ip() && action.when() != When::Running),
                "{what}: needs the VM's address, so `when` can only be \"running\""
            );
            if let Some(key) = action.key {
                ensure!(
                    !key.is_whitespace() && !key.is_control(),
                    "{what}: key must be a visible character"
                );
                ensure!(
                    !RESERVED_KEYS.contains(key),
                    "{what}: key \"{key}\" is already used by virtty"
                );
                if let Some(other) = keys.insert(key, id) {
                    bail!("{what}: key \"{key}\" is already used by actions.{other}");
                }
            }
        }
        if let Some(id) = &self.default_action {
            ensure!(
                self.actions.contains_key(id),
                "default_action: there is no action \"{id}\""
            );
        }
        Ok(())
    }

    /// Scan the network by itself for running VMs without a known address.
    pub fn auto_scan(&self) -> bool {
        self.auto_scan.unwrap_or(true)
    }

    /// The vars for one VM. Later `[[vm]]` rules win over earlier ones.
    pub fn vars_for(&self, vm: &str) -> BTreeMap<String, String> {
        let mut vars = self.vars.clone();
        for rule in self.vm.iter().filter(|rule| matches(&rule.pattern, vm)) {
            vars.extend(rule.vars.clone());
        }
        vars
    }

    /// The screen on which this VM's viewer fills the screen; `None` for a normal window.
    pub fn viewer_screen_for(&self, vm: &str) -> Option<&str> {
        self.vm
            .iter()
            .rev()
            .filter(|rule| matches(&rule.pattern, vm))
            .find_map(|rule| rule.viewer_screen.as_deref())
            .or(self.viewer_screen.as_deref())
            // Lets a rule undo the general setting.
            .filter(|screen| !screen.is_empty())
    }
}

/// Where programs keep their settings, usually `~/.config`.
pub fn config_dir() -> Option<PathBuf> {
    Some(match env::var_os("XDG_CONFIG_HOME") {
        Some(dir) if Path::new(&dir).is_absolute() => PathBuf::from(dir),
        _ => PathBuf::from(env::var_os("HOME")?).join(".config"),
    })
}

fn default_path() -> Option<PathBuf> {
    Some(config_dir()?.join("virtty/config.toml"))
}

/// Shell-style match with `*` and `?`.
fn matches(pattern: &str, text: &str) -> bool {
    let mut rest = pattern.chars();
    match rest.next() {
        None => text.is_empty(),
        Some('*') => {
            let rest = rest.as_str();
            text.char_indices()
                .map(|(i, _)| i)
                .chain([text.len()])
                .any(|i| matches(rest, &text[i..]))
        }
        Some(p) => {
            let mut text = text.chars();
            text.next().is_some_and(|t| p == '?' || p == t) && matches(rest.as_str(), text.as_str())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_example_is_valid_also_with_everything_enabled() {
        let example = include_str!("../config.example.toml");
        let config = Config::parse(example).unwrap();
        assert_eq!(config.default_action.as_deref(), Some("ssh"));
        assert_eq!(config.actions.keys().collect::<Vec<_>>(), ["ssh", "update"]);

        // Uncomment the settings, which start "# word =", "# [" or are continued lines.
        let enabled: String = example
            .lines()
            .map(|line| match line.strip_prefix("# ") {
                Some(rest)
                    if rest.starts_with(['[', ' '])
                        || rest
                            .split_once(" = ")
                            .is_some_and(|(k, _)| !k.contains(' ')) =>
                {
                    rest
                }
                _ => line,
            })
            .map(|line| format!("{line}\n"))
            .collect();
        let config = Config::parse(&enabled).unwrap();
        assert_eq!(config.actions["export"].when(), When::Stopped);
        assert_eq!(config.before_viewer.len(), 14);
        assert_eq!(config.vars_for("db01")["user"], "postgres");
        assert_eq!(config.vars_for("web")["user"], "alice");
        assert_eq!(config.viewer_screen_for("db01"), Some("DP-2"));
        assert_eq!(config.viewer_screen_for("web"), Some("DP-1"));
    }

    #[test]
    fn mistakes_are_reported() {
        let action = |fields: &str| format!("[actions.a]\nlabel = 'A'\n{fields}");
        for (text, expected) in [
            ("colour = 1".into(), "colour"),
            (action("run = ['x']\nkye = 'u'"), "kye"),
            (action("run = []"), "empty"),
            (action("run = ['{usr}']"), "{usr}"),
            (action("run = ['x']\nkey = 'x'"), "used by virtty"),
            (action("run = ['x']\nkey = ' '"), "visible"),
            (action("run = ['x']\nkey = 'up'"), "key"),
            (action("run = ['{ip}']\nwhen = 'any'"), "running"),
            (
                action("run = ['x']\nkey = 'u'\n[actions.b]\nlabel = 'B'\nrun = ['x']\nkey = 'u'"),
                "actions.a",
            ),
            ("default_action = 'nope'".into(), "nope"),
            ("before_viewer = ['{ip}']".into(), "{ip}"),
            ("[vars]\nip = '1'".into(), "built in"),
        ] {
            let error = format!("{:#}", Config::parse(&text).unwrap_err());
            assert!(error.contains(expected), "{text}\n{error}");
        }
    }

    #[test]
    fn a_rule_can_go_back_to_a_window() {
        let config =
            Config::parse("viewer_screen = 'DP-1'\n[[vm]]\nmatch = 'a'\nviewer_screen = ''")
                .unwrap();
        assert_eq!(config.viewer_screen_for("a"), None);
        assert_eq!(config.viewer_screen_for("b"), Some("DP-1"));
        assert_eq!(Config::default().viewer_screen_for("b"), None);
    }

    #[test]
    fn only_a_named_file_has_to_exist() {
        assert!(Config::load(Some("/no/such/file.toml".into())).is_err());
    }

    #[test]
    fn wildcards() {
        for (pattern, text, expected) in [
            ("db*", "db01", true),
            ("db*", "mydb", false),
            ("*db*", "mydb1", true),
            ("db?", "db1", true),
            ("db?", "db", false),
            ("*", "", true),
            ("é?", "éa", true),
        ] {
            assert_eq!(matches(pattern, text), expected, "{pattern} {text}");
        }
    }
}
