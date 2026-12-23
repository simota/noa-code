use std::collections::{BTreeMap, BTreeSet};
use std::io;

use serde::Deserialize;
use serde_json::{Map, Value};

#[derive(Clone, Default)]
pub(super) struct UserConfig {
    fields: Map<String, Value>,
    schema: BTreeMap<String, OptionSchema>,
    values: Map<String, Value>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct OptionSchema {
    #[serde(rename = "type")]
    kind: Kind,
    #[serde(rename = "title")]
    _title: String,
    #[serde(rename = "description")]
    _description: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    sensitive: bool,
    #[serde(default)]
    multiple: bool,
    default: Option<Value>,
    options: Option<Vec<String>>,
    #[serde(rename = "placeholder")]
    _placeholder: Option<String>,
    min: Option<f64>,
    max: Option<f64>,
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Kind {
    String,
    Number,
    Boolean,
    Directory,
    File,
}

impl OptionSchema {
    fn validate(&self, value: &Value) -> Result<(), &'static str> {
        if self.multiple {
            let values = value.as_array().ok_or("Expected a JSON array of strings")?;
            if !values.iter().all(Value::is_string) {
                return Err("Expected a JSON array of strings");
            }
            if values
                .iter()
                .filter_map(Value::as_str)
                .any(|text| text.contains('\0'))
            {
                return Err("This value contains a NUL character");
            }
            if self.required && values.is_empty() {
                return Err("Enter at least one value");
            }
            return Ok(());
        }
        match self.kind {
            Kind::String | Kind::Directory | Kind::File => {
                let value = value.as_str().ok_or("Expected text")?;
                if value.contains('\0') {
                    return Err("This value contains a NUL character");
                }
                if self.required && value.is_empty() {
                    return Err("This option is required");
                }
                if self
                    .options
                    .as_ref()
                    .is_some_and(|choices| !choices.iter().any(|choice| choice == value))
                {
                    return Err("Choose one of the listed options");
                }
            }
            Kind::Boolean => {
                value.as_bool().ok_or("Expected a Boolean")?;
            }
            Kind::Number => {
                let value = value.as_f64().ok_or("Expected a number")?;
                if self.min.is_some_and(|min| value < min)
                    || self.max.is_some_and(|max| value > max)
                {
                    return Err("The number is outside the allowed range");
                }
            }
        }
        Ok(())
    }

    fn validate_schema(&self) -> Result<(), &'static str> {
        if self.multiple && self.kind != Kind::String {
            return Err("multiple requires type string");
        }
        if (self.min.is_some() || self.max.is_some())
            && (self.kind != Kind::Number
                || self.min.zip(self.max).is_some_and(|(min, max)| min > max))
        {
            return Err("Invalid numeric bounds");
        }
        if let Some(options) = &self.options {
            if self.kind != Kind::String || self.multiple || self.sensitive {
                return Err("options requires a non-sensitive single string");
            }
            let unique: BTreeSet<_> = options.iter().collect();
            if options.is_empty()
                || unique.len() != options.len()
                || options.iter().any(|option| {
                    option.trim().is_empty()
                        || option.chars().count() > 64
                        || option.chars().any(char::is_control)
                })
            {
                return Err("Invalid option labels");
            }
            if !self.required && self.default.is_none() {
                return Err("options requires a default value or required: true");
            }
        }
        if let Some(default) = &self.default {
            self.validate(default)?;
        }
        Ok(())
    }
}

impl UserConfig {
    pub(super) fn parse(value: Option<&Value>) -> io::Result<Self> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let fields = value.as_object().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "userConfig must be an object")
        })?;
        let mut schema = BTreeMap::new();
        for (key, field) in fields {
            let invalid = |reason: &str| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid userConfig option {key:?}: {reason}"),
                )
            };
            if !key
                .as_bytes()
                .first()
                .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
                || !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            {
                return Err(invalid("expected an identifier"));
            }
            let option: OptionSchema = serde_json::from_value(field.clone())
                .map_err(|_| invalid("invalid option definition"))?;
            option.validate_schema().map_err(invalid)?;
            schema.insert(key.clone(), option);
        }
        let mut config = Self {
            fields: fields.clone(),
            schema,
            values: Map::new(),
        };
        config.apply(&Map::new());
        Ok(config)
    }

    pub(super) fn apply(&mut self, settings: &Map<String, Value>) {
        self.values = self
            .schema
            .iter()
            .filter_map(|(key, schema)| {
                if schema.sensitive {
                    return None;
                }
                let value = settings
                    .get(key)
                    .filter(|value| schema.validate(value).is_ok())
                    .or(schema.default.as_ref())?;
                Some((key.to_owned(), value.clone()))
            })
            .collect();
    }

    pub(super) fn fields(&self) -> &Map<String, Value> {
        &self.fields
    }

    pub(super) fn values(&self) -> &Map<String, Value> {
        &self.values
    }

    pub(super) fn strings(&self) -> BTreeMap<String, String> {
        self.values
            .iter()
            .map(|(key, value)| {
                let text = match value {
                    Value::Array(items) => items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(","),
                    Value::String(text) => text.clone(),
                    _ => value.to_string(),
                };
                (key.clone(), text)
            })
            .collect()
    }

    pub(super) fn markdown_strings(&self) -> BTreeMap<String, String> {
        let mut values = self.strings();
        values.extend(
            self.schema
                .iter()
                .filter(|(_, option)| option.sensitive)
                .map(|(key, _)| (key.to_owned(), "[sensitive option]".to_owned())),
        );
        values
    }

    pub(super) fn validate_public(&self, key: &str, value: &Value) -> Result<(), &'static str> {
        let schema = self.schema.get(key).ok_or("Unknown configuration option")?;
        if schema.sensitive {
            return Err("This option requires secure credential storage");
        }
        schema.validate(value)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn public_options_keep_types_and_fall_back_to_valid_defaults_without_using_sensitive_values() {
        let mut config = UserConfig::parse(Some(&json!({
            "count":{"type":"number","title":"Count","description":"Fixture","min":0,"max":5,"default":2},
            "tags":{"type":"string","title":"Tags","description":"Fixture","multiple":true},
            "enabled":{"type":"boolean","title":"Enabled","description":"Fixture","default":true},
            "privateValue":{"type":"string","title":"Private value","description":"Fixture","sensitive":true}
        }))).unwrap();
        let settings =
            json!({"count":6,"tags":["one","two"],"enabled":false,"privateValue":"fixture"});
        config.apply(settings.as_object().unwrap());
        assert_eq!(config.values().get("count"), Some(&json!(2)));
        assert_eq!(config.values().get("tags"), Some(&json!(["one", "two"])));
        assert_eq!(config.values().get("enabled"), Some(&json!(false)));
        assert_eq!(
            config.strings().get("tags").map(String::as_str),
            Some("one,two")
        );
        assert!(!config.values().contains_key("privateValue"));
        assert!(config.validate_public("count", &json!(6)).is_err());
        assert!(
            config
                .validate_public("privateValue", &json!("fixture"))
                .is_err()
        );
    }

    #[test]
    fn schema_rejects_an_unknown_key_or_an_invalid_choice_default() {
        assert!(UserConfig::parse(Some(&json!({
            "mode":{"type":"string","title":"Mode","description":"Fixture","options":["one"],"default":"two"}
        }))).is_err());
        assert!(
            UserConfig::parse(Some(&json!({
                "mode":{"type":"string","title":"Mode","description":"Fixture","typo":true}
            })))
            .is_err()
        );
    }
}
