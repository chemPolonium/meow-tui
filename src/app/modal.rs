use crate::form::{Field, FormState};

#[derive(Clone, Debug)]
pub enum Modal {
    Form(FormModal),
    Confirm(ConfirmModal),
    Info(InfoModal),
}

#[derive(Clone, Debug)]
pub struct FormModal {
    pub title: String,
    pub fields: Vec<Field>,
    pub selected: usize,
    pub editing: bool,
    pub edit: TextEdit,
    pub action: FormAction,
    pub error: Option<String>,
    pub hint: String,
}

impl FormModal {
    pub fn new(
        title: impl Into<String>,
        fields: Vec<Field>,
        action: FormAction,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            title: title.into(),
            fields,
            selected: 0,
            editing: false,
            edit: TextEdit::default(),
            action,
            error: None,
            hint: hint.into(),
        }
    }

    pub fn from_state(
        title: impl Into<String>,
        state: &FormState,
        action: FormAction,
        hint: impl Into<String>,
    ) -> Self {
        Self::new(title, state.fields.clone(), action, hint)
    }

    pub fn selected_field(&self) -> Option<&Field> {
        self.fields.get(self.selected)
    }

    pub fn selected_field_mut(&mut self) -> Option<&mut Field> {
        self.fields.get_mut(self.selected)
    }

    pub fn up(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.selected = if self.selected == 0 {
            self.fields.len() - 1
        } else {
            self.selected - 1
        };
    }

    pub fn down(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.fields.len();
    }

    pub fn begin_edit(&mut self) {
        if let Some(field) = self.fields.get(self.selected) {
            self.edit = TextEdit::new(&field.value);
            self.editing = true;
            self.error = None;
        }
    }

    pub fn commit_edit(&mut self) {
        if !self.editing {
            return;
        }
        let value = self.edit.value();
        if let Some(field) = self.fields.get_mut(self.selected) {
            field.value = value;
        }
        self.editing = false;
    }

    pub fn cancel_edit(&mut self) {
        self.editing = false;
        self.edit = TextEdit::default();
    }

    pub fn value(&self, key: &str) -> String {
        self.fields
            .iter()
            .find(|field| field.key == key)
            .map(|field| field.value.clone())
            .unwrap_or_default()
    }
}

#[derive(Clone, Debug)]
pub enum FormAction {
    AddSubscription,
    AddGroup,
    EditGroup(String),
    AddRule,
    EditRule(usize),
    ReplaceRulesFromFile,
    SubscriptionTls(String),
    SaveGeoData,
    FilterSubscriptions,
    FilterGroups,
    FilterRules,
    FilterConnections,
    FilterLogs,
}

#[derive(Clone, Debug)]
pub struct ConfirmModal {
    pub title: String,
    pub message: String,
    pub action: ConfirmAction,
}

#[derive(Clone, Debug)]
pub enum ConfirmAction {
    DeleteSubscription(String),
    DeleteGroup(String),
    DeleteRule(usize),
    CloseConnection(String),
    CloseAllConnections,
    RestartKernel,
    Quit,
}

#[derive(Clone, Debug)]
pub struct InfoModal {
    pub title: String,
    pub body: String,
    pub scroll: u16,
}

/// A tiny character-oriented single-line editor.
#[derive(Clone, Debug, Default)]
pub struct TextEdit {
    pub chars: Vec<char>,
    pub cursor: usize,
}

impl TextEdit {
    pub fn new(value: &str) -> Self {
        let chars: Vec<char> = value.chars().collect();
        let cursor = chars.len();
        Self { chars, cursor }
    }

    pub fn value(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn insert(&mut self, c: char) {
        self.chars.insert(self.cursor, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.chars.remove(self.cursor);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.chars.len() {
            self.chars.remove(self.cursor);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        if self.cursor < self.chars.len() {
            self.cursor += 1;
        }
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.chars.len();
    }

    /// Split at the cursor for rendering: (before, after).
    pub fn split(&self) -> (String, String) {
        let before: String = self.chars[..self.cursor].iter().collect();
        let after: String = self.chars[self.cursor..].iter().collect();
        (before, after)
    }
}
