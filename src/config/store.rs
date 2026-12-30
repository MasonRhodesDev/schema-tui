use anyhow::{anyhow, Result};
use serde_json::{Map, Value};
use std::collections::HashMap;

pub struct ConfigStore {
    values: HashMap<String, Value>,
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigStore {
    pub fn new() -> Self {
        Self {
            values: HashMap::new(),
        }
    }

    pub fn from_map(values: HashMap<String, Value>) -> Self {
        Self { values }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn set(&mut self, key: String, value: Value) {
        self.values.insert(key, value);
    }

    pub fn get_nested(&self, path: &str) -> Option<&Value> {
        let parts: Vec<&str> = path.split('.').collect();
        let mut current = self.values.get(parts[0])?;

        for part in &parts[1..] {
            current = current.get(part)?;
        }

        Some(current)
    }

    pub fn set_nested(&mut self, path: &str, value: Value) -> Result<()> {
        let mut parts = path.split('.');
        let first = parts.next().unwrap_or_default().to_string();
        let mut parts: Vec<&str> = parts.collect();
        let Some(leaf) = parts.pop() else {
            self.values.insert(first, value);
            return Ok(());
        };

        let mut table = Self::table_at(self.values.entry(first).or_insert(Value::Null), path)?;
        for part in parts {
            table = Self::table_at(table.entry(part).or_insert(Value::Null), path)?;
        }
        table.insert(leaf.to_string(), value);
        Ok(())
    }

    fn table_at<'a>(value: &'a mut Value, path: &str) -> Result<&'a mut Map<String, Value>> {
        if value.is_null() {
            *value = Value::Object(Map::new());
        }
        value
            .as_object_mut()
            .ok_or_else(|| anyhow!("cannot set {path}: a parent of it is not a table"))
    }

    pub fn as_map(&self) -> &HashMap<String, Value> {
        &self.values
    }

    /// Flatten nested structure to dot-notation keys
    /// {"general": {"wallpaper": "x"}} -> {"general.wallpaper": "x"}
    pub fn as_flat_map(&self) -> HashMap<String, Value> {
        let mut flat = HashMap::new();
        for (key, value) in &self.values {
            Self::flatten_value(key, value, &mut flat);
        }
        flat
    }

    fn flatten_value(prefix: &str, value: &Value, output: &mut HashMap<String, Value>) {
        match value {
            Value::Object(map) => {
                for (key, val) in map {
                    let new_key = format!("{}.{}", prefix, key);
                    Self::flatten_value(&new_key, val, output);
                }
            }
            _ => {
                output.insert(prefix.to_string(), value.clone());
            }
        }
    }
}
