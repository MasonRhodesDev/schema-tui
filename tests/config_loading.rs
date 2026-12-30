use schema_tui::config::{expand_env_vars, ConfigLoader, ConfigSaver, ConfigStore};
use schema_tui::SchemaParser;
use serde_json::json;
use std::env;
use std::io::Write;
use tempfile::NamedTempFile;

#[test]
fn test_load_toml_config() {
    let toml_content = r#"
[general]
name = "Test User"
age = 30
enabled = true

[paths]
home = "~/Documents"
    "#;

    let config = ConfigLoader::from_toml_string(toml_content).unwrap();

    let name = config.get_nested("general.name").unwrap();
    assert_eq!(name.as_str().unwrap(), "Test User");

    let age = config.get_nested("general.age").unwrap();
    assert_eq!(age.as_i64().unwrap(), 30);
}

#[test]
fn test_env_var_expansion_tilde() {
    let input = "~/config.toml";
    let result = expand_env_vars(input);

    // Should not start with tilde after expansion
    assert!(!result.starts_with("~"));
    assert!(result.contains("config.toml"));
}

#[test]
fn test_env_var_expansion_dollar() {
    env::set_var("TEST_VAR_123", "test_value");

    let input = "$TEST_VAR_123/file.txt";
    let result = expand_env_vars(input);

    assert_eq!(result, "test_value/file.txt");
}

#[test]
fn test_env_var_expansion_braces() {
    env::set_var("TEST_VAR_456", "another_value");

    let input = "${TEST_VAR_456}/config";
    let result = expand_env_vars(input);

    assert_eq!(result, "another_value/config");
}

#[test]
fn test_config_store_nested_access() {
    let mut store = ConfigStore::new();

    store
        .set_nested("section.field", serde_json::json!("value"))
        .unwrap();

    let retrieved = store.get_nested("section.field").unwrap();
    assert_eq!(retrieved.as_str().unwrap(), "value");
}

#[test]
fn test_config_from_file() {
    let mut temp_file = NamedTempFile::new().unwrap();
    writeln!(temp_file, "[test]").unwrap();
    writeln!(temp_file, "key = \"value\"").unwrap();

    let config = ConfigLoader::from_toml_file(temp_file.path()).unwrap();
    let value = config.get_nested("test.key").unwrap();

    assert_eq!(value.as_str().unwrap(), "value");
}

#[test]
fn setting_a_path_below_a_plain_value_is_an_error_and_keeps_the_value() {
    let mut store = ConfigStore::new();
    store.set_nested("styles.overrides", json!("")).unwrap();

    for path in ["styles.overrides.app", "styles.overrides.com.app"] {
        assert!(store.set_nested(path, json!("chat")).is_err());
    }

    assert_eq!(store.get_nested("styles.overrides"), Some(&json!("")));
}

#[test]
fn numbers_that_json_cannot_hold_load_as_text() {
    let config = ConfigLoader::from_toml_string("limits = [inf, -inf, nan]").unwrap();

    assert_eq!(config.get("limits"), Some(&json!(["inf", "-inf", "NaN"])));
}

const SCHEMA: &str = r#"{
    "version": "1.0",
    "sections": [
        {
            "id": "general",
            "title": "General",
            "fields": [
                { "id": "name", "label": "Name", "description": "Text", "type": "string", "default": "none" },
                { "id": "size", "label": "Size", "description": "Whole number", "type": "number", "default": 3 }
            ]
        }
    ]
}"#;

#[test]
fn a_new_file_holds_defaults_and_values_outside_the_schema() {
    let schema = SchemaParser::from_string(SCHEMA).unwrap();
    let source = r#"
rules = [{ match = "x" }]

[general]
name = { first = "a" }

[general.extra]
"dotted.key" = 'C:\new'

[other]
list = [1, 2.5]
"#;
    let store = ConfigLoader::from_toml_string(source).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");

    ConfigSaver::save_toml(&store, &schema, &path).unwrap();

    let saved: toml::Value = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let mut expected: toml::Value = toml::from_str(source).unwrap();
    expected["general"]
        .as_table_mut()
        .unwrap()
        .insert("size".to_string(), toml::Value::Integer(3));
    assert_eq!(saved, expected);
}

#[test]
fn a_save_that_would_erase_a_table_fails_and_keeps_the_file() {
    let schema = SchemaParser::from_string(SCHEMA).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let content = "[general.name]\nfirst = \"a\"\n";
    std::fs::write(&path, content).unwrap();
    let mut store = ConfigStore::new();
    store.set_nested("general.name", json!("b")).unwrap();

    assert!(ConfigSaver::save_toml(&store, &schema, &path).is_err());

    assert_eq!(std::fs::read_to_string(&path).unwrap(), content);
}
