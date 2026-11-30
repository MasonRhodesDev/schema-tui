pub mod config;
pub mod options;
pub mod schema;
pub mod tui;

// Re-export commonly used types
pub use config::{ConfigLoader, ConfigSaver, ConfigStore};
pub use options::{OptionProvider, OptionResolver};
pub use schema::{ConfigSchema, FieldType, OptionSource, SchemaField, SchemaParser, UIWidget};
pub use tui::{SchemaTUI, SchemaTUIBuilder, Theme, Widget, WidgetResult};

#[cfg(test)]
mod tests {
    use super::{SchemaParser, SchemaTUIBuilder};
    use serde_json::Value;
    use std::collections::HashMap;

    const SCHEMA: &str = r#"{
        "version": "1.0",
        "sections": [
            {
                "id": "general",
                "title": "General",
                "fields": [
                    { "id": "name", "label": "Name", "description": "Display name", "type": "string", "default": "fallback" },
                    { "id": "enabled", "label": "Enabled", "description": "Feature toggle", "type": "boolean", "default": true }
                ]
            }
        ]
    }"#;

    #[test]
    fn builder_without_schema_fails() {
        assert!(SchemaTUIBuilder::new().build().is_err());
    }

    #[test]
    fn builder_merges_schema_defaults_under_initial_values() {
        let schema = SchemaParser::from_string(SCHEMA).unwrap();
        let initial = HashMap::from([(
            "general.name".to_string(),
            Value::String("explicit".to_string()),
        )]);

        let tui = SchemaTUIBuilder::new()
            .schema(schema)
            .initial_values(initial)
            .build()
            .unwrap();

        assert_eq!(
            tui.get_value("general.name"),
            Some(&Value::String("explicit".to_string()))
        );
        assert_eq!(tui.get_value("general.enabled"), Some(&Value::Bool(true)));
    }
}
