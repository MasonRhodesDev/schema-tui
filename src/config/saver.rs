use super::{ConfigLoader, ConfigStore};
use crate::schema::{ConfigSchema, FieldType};
use anyhow::{anyhow, bail, Result};
use serde_json::{Map, Value};
use std::io::ErrorKind;
use std::path::Path;
use toml_edit::{DocumentMut, Item, Table, TableLike};

pub struct ConfigSaver;

impl ConfigSaver {
    pub fn save_toml(
        store: &ConfigStore,
        schema: &ConfigSchema,
        path: impl AsRef<Path>,
    ) -> Result<()> {
        let path = path.as_ref();
        let content = match std::fs::read_to_string(path) {
            Ok(content) => content,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                Self::generate_toml_with_comments(store, schema)?
            }
            Err(e) => return Err(e.into()),
        };
        std::fs::write(path, Self::merge_into_toml(&content, store)?)?;
        Ok(())
    }

    fn merge_into_toml(content: &str, store: &ConfigStore) -> Result<String> {
        let mut document: DocumentMut = content.parse()?;
        let current = ConfigLoader::from_toml_string_with_expansion(content, false)?;
        Self::merge_table(
            document.as_table_mut(),
            &Self::to_map(&current),
            &Self::to_map(store),
        )?;
        Ok(document.to_string())
    }

    fn to_map(store: &ConfigStore) -> Map<String, Value> {
        store.as_map().clone().into_iter().collect()
    }

    fn merge_table(
        table: &mut dyn TableLike,
        current: &Map<String, Value>,
        changes: &Map<String, Value>,
    ) -> Result<()> {
        for (key, change) in changes {
            let existing = current.get(key);
            if existing == Some(change) {
                continue;
            }
            match (table.get_mut(key), existing, change) {
                (Some(item), Some(Value::Object(current)), Value::Object(changes)) => {
                    let table = item
                        .as_table_like_mut()
                        .ok_or_else(|| anyhow!("{key} is not a table"))?;
                    Self::merge_table(table, current, changes)?;
                }
                (Some(_), Some(Value::Object(_)), _) => {
                    bail!("{key} is a table in the file and would be erased")
                }
                (Some(_), _, Value::Object(_)) => {
                    bail!("{key} is not a table in the file and would be erased")
                }
                (Some(item), _, _) => {
                    let mut value = Self::to_toml_value(change)?;
                    if let Some(old) = item.as_value() {
                        *value.decor_mut() = old.decor().clone();
                    }
                    *item = Item::Value(value);
                }
                (None, _, _) => {
                    table.insert(key, Self::to_toml_item(change)?);
                }
            }
        }
        Ok(())
    }

    fn to_toml_item(value: &Value) -> Result<Item> {
        match value {
            Value::Object(map) => {
                let mut table = Table::new();
                for (key, value) in map {
                    table.insert(key, Self::to_toml_item(value)?);
                }
                Ok(Item::Table(table))
            }
            _ => Ok(Item::Value(Self::to_toml_value(value)?)),
        }
    }

    fn to_toml_value(value: &Value) -> Result<toml_edit::Value> {
        Ok(match value {
            Value::String(s) => s.as_str().into(),
            Value::Bool(b) => (*b).into(),
            Value::Number(n) => match (n.as_i64(), n.as_f64()) {
                (Some(i), _) => i.into(),
                (None, Some(f)) => f.into(),
                (None, None) => bail!("{n} does not fit in a TOML number"),
            },
            Value::Array(items) => items
                .iter()
                .map(Self::to_toml_value)
                .collect::<Result<toml_edit::Array>>()?
                .into(),
            Value::Object(map) => map
                .iter()
                .map(|(key, value)| Ok((key.as_str(), Self::to_toml_value(value)?)))
                .collect::<Result<toml_edit::InlineTable>>()?
                .into(),
            Value::Null => bail!("TOML has no null value"),
        })
    }

    fn generate_toml_with_comments(store: &ConfigStore, schema: &ConfigSchema) -> Result<String> {
        let mut output = String::new();

        // Header
        if let Some(title) = &schema.title {
            output.push_str(&format!("# {}\n", title));
        }
        if let Some(desc) = &schema.description {
            output.push_str(&format!("# {}\n", desc));
        }
        output.push_str("# This file is auto-generated but safe to edit manually\n\n");

        for section in &schema.sections {
            output.push_str(&format!("[{}]\n", section.id));

            if let Some(desc) = &section.description {
                output.push_str(&format!("# {}\n", desc));
            }

            for field in &section.fields {
                output.push_str(&format!("# {}\n", field.description));

                let field_key = format!("{}.{}", section.id, field.id);
                let value = if let Some(v) = store.get_nested(&field_key) {
                    Some(v.clone())
                } else {
                    Self::get_default_value(&field.field_type)
                };

                if let Some(val) = value {
                    let value_str = Self::to_toml_value(&val)?;
                    output.push_str(&format!("{} = {}\n\n", field.id, value_str));
                } else {
                    // Write empty string for missing values
                    output.push_str(&format!("{} = \"\"\n\n", field.id));
                }
            }

            output.push('\n');
        }

        Ok(output)
    }

    fn get_default_value(field_type: &FieldType) -> Option<Value> {
        match field_type {
            FieldType::String { default, .. } => default.as_ref().map(|s| Value::String(s.clone())),
            FieldType::Number { default, .. } => {
                default.as_ref().map(|n| Value::Number((*n).into()))
            }
            FieldType::Float { default, .. } => default
                .as_ref()
                .and_then(|f| serde_json::Number::from_f64(*f).map(Value::Number)),
            FieldType::Boolean { default } => Some(Value::Bool(*default)),
            FieldType::Enum { default, .. } => default.as_ref().map(|s| Value::String(s.clone())),
            FieldType::Path { default, .. } => default.as_ref().map(|s| Value::String(s.clone())),
        }
    }
}
