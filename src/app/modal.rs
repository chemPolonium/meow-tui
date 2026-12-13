use crate::form::{Field, FormState};
use crate::rule_files::RuleFile;

#[derive(Clone, Debug)]
pub enum Modal {
    Form(FormModal),
    Confirm(ConfirmModal),
    Info(InfoModal),
    YamlEditor(YamlEditorModal),
    RuleFiles(RuleFilesModal),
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
    pub scroll: usize,
    pub follow: bool,
    /// Updated by the renderer so wheel scrolling knows the visible height.
    pub view_height: usize,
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
            scroll: 0,
            follow: true,
            view_height: 0,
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
        self.follow = true;
    }

    pub fn down(&mut self) {
        if self.fields.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.fields.len();
        self.follow = true;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.follow = false;
        let max = self.fields.len().saturating_sub(self.view_height.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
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
    SubscriptionTls(String),
    SaveGeoData,
    FilterSubscriptions,
    FilterGroups,
    FilterRules,
    FilterConnections,
    FilterLogs,
    AddRuleFile,
    RenameRuleFile(String),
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
    DeleteRuleFile(String),
}

#[derive(Clone, Debug)]
pub struct InfoModal {
    pub title: String,
    pub body: String,
    pub scroll: u16,
}

/// Multi-line YAML override editor used by the "编辑覆写配置" modal.
///
/// The cursor is stored as a character index, not a byte offset, so editing
/// CJK comments and rule payloads stays predictable.
#[derive(Clone, Debug)]
pub struct YamlEditorModal {
    pub title: String,
    pub lines: Vec<String>,
    pub row: usize,
    pub col: usize,
    pub scroll: usize,
    pub hscroll: usize,
    pub follow: bool,
    /// Updated by the renderer so wheel scrolling knows the visible height.
    pub view_height: usize,
    pub error: Option<String>,
    pub dirty: bool,
    pub rule_file_id: Option<String>,
}

impl YamlEditorModal {
    pub fn new(title: impl Into<String>, text: impl Into<String>) -> Self {
        let text = text.into().replace("\r\n", "\n").replace('\r', "");
        let mut lines: Vec<String> = text.split('\n').map(ToString::to_string).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            title: title.into(),
            lines,
            row: 0,
            col: 0,
            scroll: 0,
            hscroll: 0,
            follow: true,
            view_height: 0,
            error: None,
            dirty: false,
            rule_file_id: None,
        }
    }

    pub fn text(&self) -> String {
        self.lines.join("\n")
    }

    fn mark_edit(&mut self) {
        self.dirty = true;
        self.error = None;
        self.follow = true;
    }

    fn line_len(&self, row: usize) -> usize {
        self.lines
            .get(row)
            .map(|line| line.chars().count())
            .unwrap_or(0)
    }

    fn clamp_col(&mut self) {
        self.col = self.col.min(self.line_len(self.row));
    }

    pub fn insert_char(&mut self, ch: char) {
        if ch == '\n' {
            self.newline();
            return;
        }
        let byte = char_to_byte(&self.lines[self.row], self.col);
        self.lines[self.row].insert(byte, ch);
        self.col += 1;
        self.mark_edit();
    }

    pub fn insert_text(&mut self, text: &str) {
        let text = text.replace("\r\n", "\n").replace('\r', "");
        if text.is_empty() {
            return;
        }
        for (index, part) in text.split('\n').enumerate() {
            if index > 0 {
                self.newline();
            }
            if !part.is_empty() {
                let byte = char_to_byte(&self.lines[self.row], self.col);
                self.lines[self.row].insert_str(byte, part);
                self.col += part.chars().count();
            }
        }
        self.mark_edit();
    }

    pub fn newline(&mut self) {
        let byte = char_to_byte(&self.lines[self.row], self.col);
        let tail = self.lines[self.row].split_off(byte);
        self.lines.insert(self.row + 1, tail);
        self.row += 1;
        self.col = 0;
        self.mark_edit();
    }

    pub fn backspace(&mut self) {
        if self.col > 0 {
            let byte = char_to_byte(&self.lines[self.row], self.col - 1);
            self.lines[self.row].remove(byte);
            self.col -= 1;
            self.mark_edit();
        } else if self.row > 0 {
            let current = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.line_len(self.row);
            self.lines[self.row].push_str(&current);
            self.mark_edit();
        }
    }

    pub fn delete(&mut self) {
        if self.col < self.line_len(self.row) {
            let byte = char_to_byte(&self.lines[self.row], self.col);
            self.lines[self.row].remove(byte);
            self.mark_edit();
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
            self.mark_edit();
        }
    }

    pub fn insert_tab(&mut self) {
        self.insert_text("  ");
    }

    pub fn left(&mut self) {
        self.follow = true;
        if self.col > 0 {
            self.col -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.col = self.line_len(self.row);
        }
    }

    pub fn right(&mut self) {
        self.follow = true;
        if self.col < self.line_len(self.row) {
            self.col += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.col = 0;
        }
    }

    pub fn up(&mut self) {
        self.follow = true;
        if self.row > 0 {
            self.row -= 1;
            self.clamp_col();
        }
    }

    pub fn down(&mut self) {
        self.follow = true;
        if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.clamp_col();
        }
    }

    pub fn home(&mut self) {
        self.follow = true;
        self.col = 0;
    }

    pub fn end(&mut self) {
        self.follow = true;
        self.col = self.line_len(self.row);
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.follow = false;
        let max = self.lines.len().saturating_sub(self.view_height.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }
}

fn char_to_byte(text: &str, char_index: usize) -> usize {
    text.char_indices()
        .nth(char_index)
        .map(|(index, _)| index)
        .unwrap_or(text.len())
}

/// Full-screen manager for multiple named rule files.
#[derive(Clone, Debug)]
pub struct RuleFilesModal {
    pub files: Vec<RuleFile>,
    pub selected: usize,
    pub scroll: usize,
    pub follow: bool,
    pub view_height: usize,
    pub error: Option<String>,
}

impl RuleFilesModal {
    pub fn new(files: Vec<RuleFile>) -> Self {
        Self {
            files,
            selected: 0,
            scroll: 0,
            follow: true,
            view_height: 0,
            error: None,
        }
    }

    pub fn up(&mut self) {
        if self.files.is_empty() {
            return;
        }
        self.selected = if self.selected == 0 {
            self.files.len() - 1
        } else {
            self.selected - 1
        };
        self.follow = true;
    }

    pub fn down(&mut self) {
        if self.files.is_empty() {
            return;
        }
        self.selected = (self.selected + 1) % self.files.len();
        self.follow = true;
    }

    pub fn scroll_by(&mut self, delta: isize) {
        self.follow = false;
        let max = self.files.len().saturating_sub(self.view_height.max(1));
        self.scroll = (self.scroll as isize + delta).clamp(0, max as isize) as usize;
    }

    pub fn selected_file(&self) -> Option<&RuleFile> {
        self.files.get(self.selected)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_editor_handles_cjk_cursor_and_line_joins() {
        let mut editor = YamlEditorModal::new("编辑", "中文\nabc");
        editor.right();
        editor.insert_char('X');
        assert_eq!(editor.lines[0], "中X文");
        editor.end();
        editor.backspace();
        assert_eq!(editor.lines[0], "中X");

        editor.home();
        editor.down();
        editor.backspace();
        assert_eq!(editor.lines.len(), 1);
        assert_eq!(editor.lines[0], "中Xabc");
        assert_eq!(editor.col, 2);
        assert!(editor.dirty);
    }

    #[test]
    fn yaml_editor_pastes_multiline_text() {
        let mut editor = YamlEditorModal::new("编辑", "");
        editor.insert_text("a\nb\n");
        assert_eq!(editor.lines, vec!["a", "b", ""]);
        assert_eq!(editor.row, 2);
        assert_eq!(editor.text(), "a\nb\n");
    }

    #[test]
    fn yaml_editor_wheel_scrolls_without_moving_cursor() {
        let body = (0..50)
            .map(|index| format!("line {index}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut editor = YamlEditorModal::new("编辑", body);
        editor.view_height = 10;
        editor.scroll_by(3);
        assert_eq!(editor.row, 0);
        assert_eq!(editor.col, 0);
        assert_eq!(editor.scroll, 3);
        assert!(!editor.follow);

        editor.down();
        assert_eq!(editor.row, 1);
        assert!(editor.follow);
    }

    #[test]
    fn form_modal_wheel_scrolls_without_moving_selection() {
        let fields = (0..10)
            .map(|index| {
                Field::new(
                    &format!("field-{index}"),
                    &format!("字段 {index}"),
                    "",
                    crate::form::FieldKind::Text,
                    "",
                )
            })
            .collect();
        let mut form = FormModal::new("编辑", fields, FormAction::AddRule, "Ctrl+S");
        form.view_height = 3;
        form.scroll_by(2);
        assert_eq!(form.selected, 0);
        assert_eq!(form.scroll, 2);
        assert!(!form.follow);

        form.down();
        assert_eq!(form.selected, 1);
        assert!(form.follow);
    }
}
