use cosmic_config::CosmicConfigEntry;
use cosmic_config_derive::CosmicConfigEntry;

use crate::cap_exceptions::{CapException, default_cap_exceptions};
use crate::models::Rule;

pub const APP_ID: &str = "com.github.ragusa87.CosmicAppletWindowRules";

#[derive(Debug, Clone, CosmicConfigEntry, Eq, PartialEq)]
#[version = 1]
pub struct Config {
    pub rules: Vec<Rule>,
    /// Experimental: cap how many windows live on each workspace. While
    /// enabled, the rules above are not evaluated for new windows.
    pub cap_enabled: bool,
    /// Maximum windows per workspace when the cap is enabled (>= 1).
    pub cap_max_windows: u32,
    /// Only place new windows: never reposition existing windows to enforce
    /// the cap (manual arrangements are respected); empty-workspace gaps are
    /// still compacted away, moving whole groups without splitting them.
    pub cap_only_place_new: bool,
    /// Windows the cap never touches (dialogs and other transients the
    /// protocol can't identify). See `cap_exceptions.rs`; seeded from
    /// cosmic-comp's tiling exceptions.
    pub cap_exceptions: Vec<CapException>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            cap_enabled: false,
            cap_max_windows: 1,
            cap_only_place_new: false,
            cap_exceptions: default_cap_exceptions(),
        }
    }
}

impl Config {
    pub fn load() -> Self {
        cosmic_config::Config::new(APP_ID, Self::VERSION)
            .map(|ctx| match Self::get_entry(&ctx) {
                Ok(c) => c,
                Err((_e, c)) => c,
            })
            .unwrap_or_default()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let ctx = cosmic_config::Config::new(APP_ID, Self::VERSION)
            .map_err(|e| anyhow::anyhow!("cosmic-config init: {e}"))?;
        self.write_entry(&ctx)
            .map_err(|e| anyhow::anyhow!("cosmic-config write: {e}"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Config;
    use crate::models::{MonitorFilter, Orientation, Place, WorkspaceTarget};
    use cosmic_config::CosmicConfigEntry;

    struct TempConfig(std::path::PathBuf);

    impl TempConfig {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("windowrules-test-{}", uuid::Uuid::new_v4())))
        }

        fn ctx(&self) -> cosmic_config::Config {
            cosmic_config::Config::with_custom_path(
                "test.WindowRules",
                Config::VERSION,
                self.0.clone(),
            )
            .unwrap()
        }

        fn write_rules(&self, ron: &str) {
            let dir = self.0.join("cosmic/test.WindowRules/v1");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("rules"), ron).unwrap();
        }
    }

    impl Drop for TempConfig {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    // Exactly what `main` (before output selectors) writes, plus a rule
    // from before `target_output` / `switch_to_workspace` / `skip_empty_title`.
    const MAIN_RULES: &str = r#"[
    (
        id: "1f9f48b8-6d19-4959-bc39-75ad1149d6c8",
        label: "jetbrains-studio",
        enabled: true,
        app_id: "jetbrains-studio",
        title_contains: None,
        target: ByName("2"),
        target_output: Some("DP-4"),
        switch_to_workspace: true,
        skip_empty_title: false,
    ),
    (
        id: "461b254b-2222-4067-874c-708844295170",
        label: "slack",
        enabled: false,
        app_id: "slack",
        title_contains: Some("Huddle"),
        target: ByIndex(0),
    ),
]"#;

    #[test]
    fn rules_saved_by_main_load_unchanged() {
        let tmp = TempConfig::new();
        tmp.write_rules(MAIN_RULES);
        let cfg = Config::get_entry(&tmp.ctx()).map_err(|(e, _)| e).unwrap();

        assert_eq!(cfg.rules.len(), 2);
        let studio = &cfg.rules[0];
        assert_eq!(studio.target, WorkspaceTarget::ByName("2".into()));
        assert_eq!(studio.target_output.as_deref(), Some("DP-4"));
        assert_eq!(studio.monitor, None);
        assert!(studio.switch_to_workspace);
        assert!(!studio.skip_empty_title);

        let slack = &cfg.rules[1];
        assert_eq!(slack.target, WorkspaceTarget::ByIndex(0));
        assert_eq!(slack.target_output, None);
        assert_eq!(slack.monitor, None);
        assert!(!slack.switch_to_workspace);
        assert!(slack.skip_empty_title);
        assert_eq!(slack.title_contains.as_deref(), Some("Huddle"));
    }

    // What this branch wrote before `monitor` replaced `output_selector`.
    const SELECTOR_RULES: &str = r#"[
    (
        id: "1f9f48b8-6d19-4959-bc39-75ad1149d6c8",
        label: "code",
        enabled: true,
        app_id: "code",
        title_contains: None,
        target: ByName("1"),
        target_output: None,
        switch_to_workspace: false,
        skip_empty_title: true,
        output_selector: Some(Portrait),
    ),
    (
        id: "461b254b-2222-4067-874c-708844295170",
        label: "obsidian",
        enabled: true,
        app_id: "obsidian",
        title_contains: None,
        target: ByName("2"),
        target_output: None,
        switch_to_workspace: false,
        skip_empty_title: true,
        output_selector: Some(MakeModel(make: "Dell", model: "U2720Q")),
    ),
]"#;

    #[test]
    fn legacy_selectors_become_filters() {
        let tmp = TempConfig::new();
        tmp.write_rules(SELECTOR_RULES);
        let cfg = Config::get_entry(&tmp.ctx()).map_err(|(e, _)| e).unwrap();
        assert_eq!(
            cfg.rules[0].monitor,
            Some(MonitorFilter::orientation(Orientation::Portrait))
        );
        assert_eq!(
            cfg.rules[1].monitor,
            Some(MonitorFilter::make_model("Dell", "U2720Q"))
        );

        cfg.write_entry(&tmp.ctx()).unwrap();
        let written =
            std::fs::read_to_string(tmp.0.join("cosmic/test.WindowRules/v1/rules")).unwrap();
        assert!(!written.contains("output_selector"));
        let reloaded = Config::get_entry(&tmp.ctx()).map_err(|(e, _)| e).unwrap();
        assert_eq!(reloaded.rules, cfg.rules);
    }

    #[test]
    fn filter_rules_round_trip() {
        let tmp = TempConfig::new();
        let mut cfg = Config::default();
        let mut builtin = crate::models::Rule::new("code", WorkspaceTarget::ByName("1".into()));
        builtin.monitor = Some(MonitorFilter::place(Place::Builtin));
        let mut follow = crate::models::Rule::new("code", WorkspaceTarget::ByName("2".into()));
        follow.monitor = Some(MonitorFilter::make_model("Dell", "U2720Q"));
        let mut flat = crate::models::Rule::new("chrome", WorkspaceTarget::ByName("1".into()));
        flat.monitor = Some(MonitorFilter {
            place: Some(Place::External),
            orientation: Some(Orientation::Landscape),
            make_model: None,
        });
        cfg.rules = vec![builtin, follow, flat];

        cfg.write_entry(&tmp.ctx()).unwrap();
        let loaded = Config::get_entry(&tmp.ctx()).map_err(|(e, _)| e).unwrap();
        assert_eq!(loaded.rules, cfg.rules);
    }

    #[test]
    fn default_cap_is_off_with_max_one() {
        let c = Config::default();
        assert!(!c.cap_enabled);
        assert_eq!(c.cap_max_windows, 1);
        assert!(!c.cap_only_place_new);
    }

    #[test]
    fn default_exceptions_are_prefilled() {
        let c = Config::default();
        assert!(c.cap_exceptions.iter().any(|e| e.appid == "Steam"));
    }
}
