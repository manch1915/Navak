//! The session's settings as the agent lists them: models, modes, effort
//! and anything else, read from `configOptions` (the answer to
//! `session/new`, `session/load`, `session/resume` and
//! `session/set_config_option`, and the `config_option_update` update).
//!
//! An agent that only sends the older `modes` object (`currentModeId`,
//! `availableModes`) gets a mode option made from it, so a caller looks in
//! one place. Options of a type this build does not read (anything but
//! `select` and `boolean`) are kept by id and name with no choices, and are
//! never sent.

use navak_core::event::clip;
use serde_json::Value;

/// Options kept at most; the rest of a runaway list is dropped.
pub const MAX_OPTIONS: usize = 32;
/// Choices kept per option at most.
pub const MAX_CHOICES: usize = 256;
/// Bytes of an id, value or name kept at most.
const MAX_TEXT_BYTES: usize = 256;
/// Bytes of a description kept at most.
const MAX_DESCRIPTION_BYTES: usize = 1024;

/// What an option sets, from its `category`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Category {
    /// The session mode (OpenCode: `build`, `plan`).
    Mode,
    /// The model.
    Model,
    /// A setting of the model.
    ModelConfig,
    /// How fast the model answers.
    Speed,
    /// How much the model reasons.
    ThoughtLevel,
    /// No category, or one this build does not know (kept as given).
    Other(Option<String>),
}

impl Category {
    fn from_wire(word: Option<&str>) -> Self {
        match word {
            Some("mode") => Self::Mode,
            Some("model") => Self::Model,
            Some("model_config") => Self::ModelConfig,
            Some("speed") => Self::Speed,
            Some("thought_level") => Self::ThoughtLevel,
            other => Self::Other(other.map(|word| clip(word, MAX_TEXT_BYTES))),
        }
    }
}

/// One value a `select` option takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What is sent back in `session/set_config_option`.
    pub value: String,
    /// What to show.
    pub name: String,
    /// More words, when given.
    pub description: Option<String>,
    /// The group it was listed under, when the agent groups its choices.
    pub group: Option<String>,
}

/// The kind of an option and its current value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionValue {
    /// One of [`ConfigOption::choices`].
    Select(String),
    /// On or off.
    Boolean(bool),
    /// A type this build does not read; never sent.
    Unsupported(String),
}

/// One setting of the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    /// What `session/set_config_option` names as `configId`.
    pub id: String,
    /// What to show.
    pub name: String,
    /// More words, when given.
    pub description: Option<String>,
    /// What it sets.
    pub category: Category,
    /// Its current value.
    pub value: OptionValue,
    /// The values a `select` option takes, in the agent's order.
    pub choices: Vec<Choice>,
}

impl ConfigOption {
    /// Whether `value` is one of the option's choices.
    pub fn offers(&self, value: &str) -> bool {
        self.choices.iter().any(|choice| choice.value == value)
    }

    /// The current value of a `select` option.
    pub fn current(&self) -> Option<&str> {
        match &self.value {
            OptionValue::Select(value) => Some(value),
            _ => None,
        }
    }

    fn from_wire(option: &Value) -> Option<Self> {
        let text = |value: &Value, max: usize| value.as_str().map(|text| clip(text, max));
        let id = text(&option["id"], MAX_TEXT_BYTES)?;
        let kind = option["type"].as_str().unwrap_or("select");
        let value = match kind {
            "select" => OptionValue::Select(text(&option["currentValue"], MAX_TEXT_BYTES)?),
            "boolean" => OptionValue::Boolean(option["currentValue"].as_bool()?),
            other => OptionValue::Unsupported(clip(other, MAX_TEXT_BYTES)),
        };
        let mut choices = Vec::new();
        if matches!(value, OptionValue::Select(_)) {
            for entry in option["options"].as_array().into_iter().flatten() {
                match entry.get("options").and_then(Value::as_array) {
                    Some(inner) => {
                        let group = text(&entry["name"], MAX_TEXT_BYTES)
                            .or_else(|| text(&entry["group"], MAX_TEXT_BYTES));
                        for choice in inner {
                            push_choice(&mut choices, choice, group.clone());
                        }
                    }
                    None => push_choice(&mut choices, entry, None),
                }
            }
        }
        Some(Self {
            name: text(&option["name"], MAX_TEXT_BYTES).unwrap_or_else(|| id.clone()),
            id,
            description: text(&option["description"], MAX_DESCRIPTION_BYTES),
            category: Category::from_wire(option["category"].as_str()),
            value,
            choices,
        })
    }
}

fn push_choice(choices: &mut Vec<Choice>, choice: &Value, group: Option<String>) {
    if choices.len() >= MAX_CHOICES {
        return;
    }
    let Some(value) = choice["value"].as_str() else {
        return;
    };
    let value = clip(value, MAX_TEXT_BYTES);
    choices.push(Choice {
        name: choice["name"]
            .as_str()
            .map_or_else(|| value.clone(), |name| clip(name, MAX_TEXT_BYTES)),
        value,
        description: choice["description"]
            .as_str()
            .map(|text| clip(text, MAX_DESCRIPTION_BYTES)),
        group,
    });
}

/// Every setting of a session, in the agent's order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionConfig {
    /// The options.
    pub options: Vec<ConfigOption>,
}

impl SessionConfig {
    /// Reads the settings from a result or update that carries
    /// `configOptions`, or else the older `modes`; `None` when it has
    /// neither.
    pub fn from_value(value: &Value) -> Option<Self> {
        if let Some(list) = value.get("configOptions").and_then(Value::as_array) {
            let options = list
                .iter()
                .filter_map(ConfigOption::from_wire)
                .take(MAX_OPTIONS)
                .collect();
            return Some(Self { options });
        }
        let modes = value.get("modes").filter(|modes| modes.is_object())?;
        let current = modes["currentModeId"].as_str()?;
        let mut choices = Vec::new();
        for mode in modes["availableModes"].as_array().into_iter().flatten() {
            let Some(id) = mode["id"].as_str() else {
                continue;
            };
            let mut choice = serde_json::json!({ "value": id, "name": mode["name"] });
            if let Some(description) = mode["description"].as_str() {
                choice["description"] = description.into();
            }
            push_choice(&mut choices, &choice, None);
        }
        Some(Self {
            options: vec![ConfigOption {
                id: "mode".to_owned(),
                name: "Mode".to_owned(),
                description: None,
                category: Category::Mode,
                value: OptionValue::Select(clip(current, MAX_TEXT_BYTES)),
                choices,
            }],
        })
    }

    /// The first option of `category`.
    pub fn by_category(&self, category: &Category) -> Option<&ConfigOption> {
        self.options
            .iter()
            .find(|option| &option.category == category)
    }

    /// The option with this id.
    pub fn get(&self, id: &str) -> Option<&ConfigOption> {
        self.options.iter().find(|option| option.id == id)
    }

    /// The model option.
    pub fn model(&self) -> Option<&ConfigOption> {
        self.by_category(&Category::Model)
    }

    /// The mode option.
    pub fn mode(&self) -> Option<&ConfigOption> {
        self.by_category(&Category::Mode)
    }

    /// Records a mode the agent switched to on its own
    /// (`current_mode_update`).
    pub fn set_current_mode(&mut self, mode: &str) {
        if let Some(option) = self
            .options
            .iter_mut()
            .find(|option| option.category == Category::Mode)
        {
            option.value = OptionValue::Select(clip(mode, MAX_TEXT_BYTES));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn grouped_choices_should_keep_their_group() {
        let config = SessionConfig::from_value(&json!({ "configOptions": [{
            "id": "model", "name": "Model", "category": "model", "type": "select",
            "currentValue": "a",
            "options": [{ "group": "rec", "name": "Recommended",
                          "options": [{ "value": "a", "name": "A" }] }]
        }]}))
        .unwrap_or_default();
        let model = config.model().cloned();
        assert_eq!(model.as_ref().and_then(ConfigOption::current), Some("a"));
        assert_eq!(
            model.map(|model| model.choices[0].group.clone()),
            Some(Some("Recommended".to_owned()))
        );
    }

    #[test]
    fn modes_alone_should_read_as_a_mode_option() {
        let config = SessionConfig::from_value(&json!({ "modes": {
            "currentModeId": "ask",
            "availableModes": [{ "id": "ask", "name": "Ask" }, { "id": "code", "name": "Code" }]
        }}))
        .unwrap_or_default();
        let mode = config.mode().cloned();
        assert_eq!(mode.as_ref().and_then(ConfigOption::current), Some("ask"));
        assert!(mode.is_some_and(|mode| mode.offers("code")));
    }

    #[test]
    fn an_option_of_an_unknown_type_should_be_kept_without_choices() {
        let config = SessionConfig::from_value(&json!({ "configOptions": [
            { "id": "x", "name": "X", "type": "slider", "currentValue": 3 },
            { "id": "brave", "name": "Brave", "type": "boolean", "currentValue": true },
            { "name": "no id" }
        ]}))
        .unwrap_or_default();
        assert_eq!(config.options.len(), 2);
        assert_eq!(
            config.options[0].value,
            OptionValue::Unsupported("slider".to_owned())
        );
        assert_eq!(config.options[1].value, OptionValue::Boolean(true));
    }
}
