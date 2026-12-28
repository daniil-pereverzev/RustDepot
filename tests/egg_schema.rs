//! Pterodactyl Egg schema conformance for `deploy/pterodactyl/egg.json`.
//!
//! The panel's egg importer (`EggImporterService`) force-creates each
//! variable with the JSON keys verbatim as `egg_variables` columns, so any
//! key outside the real table schema breaks the import, and missing
//! `user_viewable`/`user_editable` attributes default to 0 (the variable
//! becomes hidden and non-editable in the panel UI). The `required` column
//! was dropped from the panel schema in 2017 — optionality is expressed via
//! `nullable` in `rules`, never via a `required` JSON key. These tests pin
//! the exact key set so a future edit cannot reintroduce the mismatch.
//!
//! Not feature-gated: the egg ships with every build, minimal ones included.

use std::collections::BTreeSet;

/// Columns of the panel `egg_variables` table (1.x schema, verified against
/// the panel migrations and schema dumps): id/egg_id/timestamps are set by
/// the importer itself, `sort_order` is optional.
const ALLOWED_KEYS: [&str; 8] = [
    "name",
    "description",
    "env_variable",
    "default_value",
    "user_viewable",
    "user_editable",
    "rules",
    "field_type",
];

/// Environment variables the panel reserves for itself.
const RESERVED_ENV: [&str; 10] = [
    "SERVER_MEMORY",
    "SERVER_IP",
    "SERVER_PORT",
    "ENV",
    "HOME",
    "USER",
    "STARTUP",
    "SERVER_UUID",
    "UUID",
    "P_SERVER_UUID",
];

fn egg() -> serde_json::Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/deploy/pterodactyl/egg.json");
    let text = std::fs::read_to_string(path).expect("read egg.json");
    serde_json::from_str(&text).expect("egg.json must be valid JSON")
}

#[test]
fn egg_variables_match_the_panel_importer_schema() {
    let egg = egg();
    assert_eq!(egg["meta"]["version"], "PTDL_v2");
    let vars = egg["variables"].as_array().expect("variables array");
    assert!(!vars.is_empty(), "egg must declare variables");

    let allowed: BTreeSet<&str> = ALLOWED_KEYS.into_iter().collect();
    let mut seen = BTreeSet::new();
    for var in vars {
        let env = var["env_variable"].as_str().expect("env_variable string");
        let obj = var.as_object().expect("variable object");
        let keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
        assert_eq!(
            keys, allowed,
            "variable {env} must carry exactly the egg_variables columns (no `required` key: that column does not exist)"
        );

        // Explicit UI flags: the panel model defaults missing attributes to
        // 0, which would hide the variable from the server owner.
        assert_eq!(var["user_viewable"], true, "{env} must be viewable");
        assert_eq!(var["user_editable"], true, "{env} must be editable");

        // Validation rules: a non-empty Laravel rule string; optionality is
        // expressed with `nullable`, never with a `required` JSON key.
        let rules = var["rules"].as_str().expect("rules string");
        assert!(!rules.trim().is_empty(), "{env} rules must not be empty");

        // env_variable: word characters only, unique, not panel-reserved.
        assert!(
            env.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
            "{env} must be a valid env var name"
        );
        assert!(!RESERVED_ENV.contains(&env), "{env} is panel-reserved");
        assert!(seen.insert(env.to_string()), "duplicate env_variable {env}");

        // field_type is carried by the official panel eggs; keep it text.
        assert_eq!(var["field_type"], "text", "{env} field_type");

        // Remaining columns are plain strings.
        for key in ["name", "description", "default_value"] {
            assert!(
                var[key].is_string(),
                "{env}.{key} must be a string, got {:?}",
                var[key]
            );
        }
    }
}

#[test]
fn optional_importer_variables_use_nullable_rules() {
    // The importer's optional configuration (MTProto credentials, Mistral
    // key) must stay optional at the panel level: empty default + nullable
    // rules, so a server without the importer imports and starts cleanly.
    let egg = egg();
    let vars = egg["variables"].as_array().expect("variables array");
    for env in ["TELEGRAM_API_ID", "TELEGRAM_API_HASH", "MISTRAL_API_KEY"] {
        let var = vars
            .iter()
            .find(|v| v["env_variable"] == env)
            .unwrap_or_else(|| panic!("{env} variable missing"));
        assert_eq!(var["default_value"], "", "{env} default must be empty");
        let rules = var["rules"].as_str().expect("rules");
        assert!(
            rules.starts_with("nullable|"),
            "{env} must be nullable so the egg works without the importer: {rules}"
        );
    }
}
