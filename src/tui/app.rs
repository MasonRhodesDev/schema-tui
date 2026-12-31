use super::terminal::{ScreenOutput, TerminalSession};
use super::theme::Theme;
use super::widgets::*;
use crate::options::OptionResolver;
use crate::schema::{ConfigSchema, FieldType, SchemaField, SchemaSection, UIWidget};
use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs},
    Frame, Terminal,
};
use serde_json::Value;
use std::collections::HashMap;

type ChangeHandler = Box<dyn Fn(&str, &Value) + Send>;

pub struct SchemaTUI {
    // Core data
    schema: ConfigSchema,
    values: HashMap<String, Value>,
    config_path: Option<std::path::PathBuf>,

    // UI state
    current_section: usize,
    current_field: usize,
    list_state: ListState,

    // Active editing
    edit_mode: bool,
    active_field: Option<String>,
    active_widgets: HashMap<String, Box<dyn Widget>>,

    // Event system
    change_handlers: Vec<ChangeHandler>,

    // Options
    option_resolver: OptionResolver,

    // Theme
    theme: Theme,

    // Status
    message: Option<String>,
    should_quit: bool,
}

impl SchemaTUI {
    pub fn new(
        schema: ConfigSchema,
        initial_values: HashMap<String, Value>,
        option_resolver: OptionResolver,
        theme: Theme,
        config_path: Option<std::path::PathBuf>,
    ) -> Self {
        let mut list_state = ListState::default();
        list_state.select(Some(0));

        // Merge defaults from schema with initial values
        let mut values = initial_values;
        for section in &schema.sections {
            for field in &section.fields {
                let field_key = format!("{}.{}", section.id, field.id);

                // Only set default if value not already present
                if let std::collections::hash_map::Entry::Vacant(e) = values.entry(field_key) {
                    if let Some(default_value) = Self::get_field_default(&field.field_type) {
                        e.insert(default_value);
                    }
                }
            }
        }

        Self {
            schema,
            values,
            config_path,
            current_section: 0,
            current_field: 0,
            list_state,
            edit_mode: false,
            active_field: None,
            active_widgets: HashMap::new(),
            change_handlers: Vec::new(),
            option_resolver,
            theme,
            message: None,
            should_quit: false,
        }
    }

    fn get_field_default(field_type: &FieldType) -> Option<Value> {
        match field_type {
            FieldType::String { default, .. } | FieldType::Path { default, .. } => {
                default.as_ref().map(|s| Value::String(s.clone()))
            }
            FieldType::Boolean { default } => Some(Value::Bool(*default)),
            FieldType::Number { default, .. } => default.map(|n| Value::Number(n.into())),
            FieldType::Float { default, .. } => default.map(Value::from),
            FieldType::Enum { default, .. } => default.as_ref().map(|s| Value::String(s.clone())),
        }
    }

    pub fn on_change<F>(&mut self, handler: F)
    where
        F: Fn(&str, &Value) + Send + 'static,
    {
        self.change_handlers.push(Box::new(handler));
    }

    pub fn get_value(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn get_all_values(&self) -> &HashMap<String, Value> {
        &self.values
    }

    pub fn run(&mut self) -> Result<()> {
        let session = TerminalSession::start()?;
        let mut terminal = Terminal::new(CrosstermBackend::new(ScreenOutput))?;
        self.run_loop(&session, &mut terminal)
    }

    fn run_loop(
        &mut self,
        session: &TerminalSession,
        terminal: &mut Terminal<CrosstermBackend<ScreenOutput>>,
    ) -> Result<()> {
        loop {
            session.draw_while_open(|| terminal.draw(|f| self.render(f)).map(|_| ()))?;

            if self.should_quit {
                break;
            }

            if event::poll(std::time::Duration::from_millis(100))? {
                if let Event::Key(key) = event::read()? {
                    self.handle_key(key)?;
                }
            }
        }

        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) -> Result<()> {
        if self.edit_mode {
            self.handle_edit_mode(key)?;
        } else {
            self.handle_navigation_mode(key)?;
        }

        Ok(())
    }

    fn handle_navigation_mode(&mut self, key: KeyEvent) -> Result<()> {
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.should_quit = true;
            }
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.should_quit = true;
            }
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.next_section();
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.previous_section();
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.next_field();
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.previous_field();
            }
            KeyCode::Enter | KeyCode::Char(' ') => {
                self.activate_current_field()?;
            }
            KeyCode::Char('e') => {
                // Check if current field has external editor action
                if let Some(field) = self.get_current_field() {
                    if matches!(field.field_type, crate::schema::FieldType::Path { .. }) {
                        self.execute_external_editor_for_field()?;
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn handle_edit_mode(&mut self, key: KeyEvent) -> Result<()> {
        if let Some(field_key) = &self.active_field.clone() {
            if let Some(widget) = self.active_widgets.get_mut(field_key) {
                match widget.handle_key(key) {
                    WidgetResult::Confirmed(value) => {
                        self.fire_change(field_key, value);
                        self.edit_mode = false;
                        self.active_field = None;
                        // Remove widget from cache so it rebuilds with fresh value next time
                        self.active_widgets.remove(field_key);
                    }
                    WidgetResult::Cancelled => {
                        self.edit_mode = false;
                        self.active_field = None;
                        self.message = Some("Cancelled".to_string());
                    }
                    WidgetResult::Changed(value) => {
                        let is_complete = self
                            .get_current_field()
                            .is_some_and(|field| field.field_type.accepts(&value));
                        if is_complete {
                            self.fire_change(field_key, value);
                        }
                    }
                    WidgetResult::Continue => {}
                }
            }
        }

        Ok(())
    }

    fn get_visible_sections(&self) -> Vec<(usize, &crate::schema::SchemaSection)> {
        self.schema
            .sections
            .iter()
            .enumerate()
            .filter(|(_, section)| {
                if let Some(condition) = &section.visible_when {
                    super::conditions::evaluate_condition(condition, &self.values)
                } else {
                    true
                }
            })
            .collect()
    }

    fn next_section(&mut self) {
        let visible = self.get_visible_sections();
        if visible.is_empty() {
            return;
        }

        // Find current in visible list and go to next
        let current_pos = visible
            .iter()
            .position(|(idx, _)| *idx == self.current_section);
        if let Some(pos) = current_pos {
            let next_pos = (pos + 1) % visible.len();
            self.current_section = visible[next_pos].0;
        } else {
            // Current not visible, go to first visible
            self.current_section = visible[0].0;
        }

        self.current_field = 0;
        self.list_state.select(Some(0));
    }

    fn previous_section(&mut self) {
        let visible = self.get_visible_sections();
        if visible.is_empty() {
            return;
        }

        // Find current in visible list and go to previous
        let current_pos = visible
            .iter()
            .position(|(idx, _)| *idx == self.current_section);
        if let Some(pos) = current_pos {
            let prev_pos = if pos == 0 { visible.len() - 1 } else { pos - 1 };
            self.current_section = visible[prev_pos].0;
        } else {
            // Current not visible, go to first visible
            self.current_section = visible[0].0;
        }

        self.current_field = 0;
        self.list_state.select(Some(0));
    }

    fn next_field(&mut self) {
        let field_count = self
            .get_current_section()
            .map(|s| s.fields.len())
            .unwrap_or(0);
        if field_count > 0 {
            self.current_field = (self.current_field + 1) % field_count;
            self.list_state.select(Some(self.current_field));
        }
    }

    fn previous_field(&mut self) {
        let field_count = self
            .get_current_section()
            .map(|s| s.fields.len())
            .unwrap_or(0);
        if field_count > 0 {
            self.current_field = if self.current_field == 0 {
                field_count - 1
            } else {
                self.current_field - 1
            };
            self.list_state.select(Some(self.current_field));
        }
    }

    fn activate_current_field(&mut self) -> Result<()> {
        let field_key = self.get_current_field_key();
        if self.refuse_uneditable_value(&field_key) {
            return Ok(());
        }
        let widget_type = self.get_current_field().map(|f| f.ui_widget);

        if let Some(wt) = widget_type {
            // Create widget if not exists
            if !self.active_widgets.contains_key(&field_key) {
                let field = self.get_current_field().unwrap();
                let widget = self.build_widget_for_field(field)?;
                self.active_widgets.insert(field_key.clone(), widget);
            }

            // Activate widget
            if let Some(widget) = self.active_widgets.get_mut(&field_key) {
                // Set current value
                if let Some(value) = self.values.get(&field_key) {
                    widget.set_value(value.clone());
                }

                // Activate the widget (transitions to editing state)
                widget.activate();

                // Enter edit mode based on widget type
                match &wt {
                    UIWidget::TextInput
                    | UIWidget::NumberInput
                    | UIWidget::Dropdown
                    | UIWidget::DropdownSearchable => {
                        self.edit_mode = true;
                        self.active_field = Some(field_key.clone());
                    }
                    UIWidget::Toggle => {
                        // Toggle activates immediately - get value will be handled below
                    }
                    _ => {}
                }
            }

            // Handle toggle fire change outside of the widget borrow
            if matches!(wt, UIWidget::Toggle) {
                if let Some(widget) = self.active_widgets.get(&field_key) {
                    self.fire_change(&field_key, widget.get_value());
                }
            }
        }

        Ok(())
    }

    fn refuse_uneditable_value(&mut self, key: &str) -> bool {
        let Some((field, value)) = self.get_current_field().zip(self.values.get(key)) else {
            return false;
        };
        if field.field_type.accepts(value) {
            return false;
        }
        let kind = match value {
            Value::Object(_) => "a table",
            Value::Array(_) => "a list",
            Value::String(_) => "text",
            Value::Number(_) => "a number",
            Value::Bool(_) => "true or false",
            Value::Null => "nothing",
        };
        self.message = Some(format!(
            "{key} cannot be edited here because it holds {kind}. The file keeps it as it is."
        ));
        true
    }

    fn fire_change(&mut self, key: &str, value: Value) {
        if let Err(e) = self.save_config(key, &value) {
            self.message = Some(format!("Could not save {key}: {e}"));
            return;
        }
        self.message = Some(format!("Saved {key}"));
        self.values.insert(key.to_string(), value.clone());

        self.invalidate_dependent_fields(key);

        for handler in &self.change_handlers {
            handler(key, &value);
        }
    }

    fn invalidate_dependent_fields(&mut self, changed_key: &str) {
        let mut fields_to_invalidate = Vec::new();

        for section in &self.schema.sections {
            for field in &section.fields {
                if let FieldType::Enum {
                    options_source: crate::schema::OptionSource::Script { depends_on, .. },
                    ..
                } = &field.field_type
                {
                    if depends_on.contains(&changed_key.to_string()) {
                        let field_key = format!("{}.{}", section.id, field.id);
                        fields_to_invalidate.push(field_key);
                    }
                }
            }
        }

        for field_key in fields_to_invalidate {
            self.active_widgets.remove(&field_key);
        }
    }

    fn save_config(&self, key: &str, value: &Value) -> Result<()> {
        if let Some(ref path) = self.config_path {
            use crate::config::{ConfigSaver, ConfigStore};

            let mut store = ConfigStore::new();
            store.set_nested(key, value.clone())?;

            ConfigSaver::save_toml(&store, &self.schema, path)?;
        }
        Ok(())
    }

    fn execute_external_editor_for_field(&mut self) -> Result<()> {
        let field_key = self.get_current_field_key();
        if self.refuse_uneditable_value(&field_key) {
            return Ok(());
        }
        let current_value = self
            .values
            .get(&field_key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        // Get editor from env or use default
        let editor = std::env::var("EDITOR").unwrap_or_else(|_| "nano".to_string());

        // Determine file extension based on field type
        let extension = if let Some(field) = self.get_current_field() {
            match &field.field_type {
                crate::schema::FieldType::Path { file_type, .. } => match file_type {
                    Some(crate::schema::FileTypeFilter::Json) => "json",
                    Some(crate::schema::FileTypeFilter::Image) => "png",
                    _ => "txt",
                },
                _ => "txt",
            }
        } else {
            "txt"
        };

        let action = super::actions::FieldAction::ExternalEditor {
            editor,
            extension: extension.to_string(),
        };

        if let Ok(Some(new_value)) = action.execute(&current_value) {
            self.fire_change(&field_key, Value::String(new_value.trim().to_string()));
        } else {
            self.message = Some("External editor cancelled or no changes".to_string());
        }

        Ok(())
    }

    fn get_current_section(&self) -> Option<&SchemaSection> {
        self.schema.sections.get(self.current_section)
    }

    fn get_current_field(&self) -> Option<&SchemaField> {
        self.get_current_section()
            .and_then(|s| s.fields.get(self.current_field))
    }

    fn get_current_field_key(&self) -> String {
        if let Some(section) = self.get_current_section() {
            if let Some(field) = self.get_current_field() {
                return format!("{}.{}", section.id, field.id);
            }
        }
        String::new()
    }

    fn build_widget_for_field(&self, field: &SchemaField) -> Result<Box<dyn Widget>> {
        let field_key = format!(
            "{}.{}",
            self.schema.sections[self.current_section].id, field.id
        );

        let widget: Box<dyn Widget> = match &field.field_type {
            FieldType::String { default, .. } => {
                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_str())
                    .or(default.as_deref())
                    .unwrap_or("");
                Box::new(TextInput::new(&field.label, initial))
            }

            FieldType::Boolean { default } => {
                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(*default);
                Box::new(Toggle::new(&field.label, initial))
            }

            FieldType::Number { default, min, max } => {
                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_i64())
                    .or(*default)
                    .unwrap_or(0);
                Box::new(NumberInput::new(&field.label, initial, *min, *max))
            }

            FieldType::Float {
                default,
                min,
                max,
                step,
            } => {
                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_f64())
                    .or(*default)
                    .unwrap_or(0.0);
                Box::new(FloatInput::new(&field.label, initial, *min, *max, *step))
            }

            FieldType::Enum {
                options_source,
                default,
            } => {
                let options = match options_source {
                    crate::schema::OptionSource::Static { values } => values.clone(),
                    crate::schema::OptionSource::Function { name } => self
                        .option_resolver
                        .resolve_from_provider(name)
                        .unwrap_or_default(),
                    crate::schema::OptionSource::Provider { provider } => self
                        .option_resolver
                        .resolve_from_provider(provider)
                        .unwrap_or_default(),
                    crate::schema::OptionSource::Script { command, .. } => self
                        .option_resolver
                        .resolve_from_script_sync(command, &self.values)
                        .unwrap_or_default(),
                    crate::schema::OptionSource::FileList {
                        directory,
                        pattern,
                        extract,
                    } => self
                        .option_resolver
                        .resolve_from_file_list(directory, pattern, extract.as_deref())
                        .unwrap_or_default(),
                };

                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_str().map(String::from))
                    .or_else(|| default.clone());

                match &field.ui_widget {
                    UIWidget::DropdownSearchable => {
                        Box::new(SearchableDropdown::new(&field.label, options, initial))
                    }
                    _ => Box::new(Dropdown::new(&field.label, options, initial)),
                }
            }

            FieldType::Path { default, .. } => {
                let initial = self
                    .values
                    .get(&field_key)
                    .and_then(|v| v.as_str())
                    .or(default.as_deref())
                    .unwrap_or("");
                Box::new(TextInput::new(&field.label, initial))
            }
        };

        Ok(widget)
    }

    fn render(&mut self, frame: &mut Frame) {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Min(0),
                Constraint::Length(4),
            ])
            .split(frame.area());

        self.render_header(frame, chunks[0]);
        self.render_tabs(frame, chunks[1]);
        self.render_content(frame, chunks[2]);
        self.render_footer(frame, chunks[3]);
    }

    fn render_header(&self, frame: &mut Frame, area: Rect) {
        let title = self.schema.title.as_deref().unwrap_or("Configuration");
        let header = Paragraph::new(vec![
            Line::from(vec![Span::styled(
                title,
                Style::default()
                    .add_modifier(Modifier::BOLD)
                    .fg(self.theme.primary),
            )]),
            Line::from(vec![Span::raw(
                self.schema.description.as_deref().unwrap_or(""),
            )]),
        ])
        .block(Block::default().borders(Borders::ALL));

        frame.render_widget(header, area);
    }

    fn render_tabs(&self, frame: &mut Frame, area: Rect) {
        let visible = self.get_visible_sections();

        let all_titles: Vec<String> = visible
            .iter()
            .map(|(_, s)| {
                if let Some(icon) = &s.icon {
                    format!("{} {}", icon, s.title)
                } else {
                    s.title.clone()
                }
            })
            .collect();

        if all_titles.is_empty() {
            return;
        }

        // Find position of current section in visible list
        let selected = visible
            .iter()
            .position(|(idx, _)| *idx == self.current_section)
            .unwrap_or(0);

        // Calculate available width for tabs (minus borders and padding)
        let available_width = area.width.saturating_sub(4) as usize;

        // Calculate tab widths (title + spacing)
        let tab_widths: Vec<usize> = all_titles.iter().map(|t| t.chars().count() + 3).collect();

        let total_width: usize = tab_widths.iter().sum();

        // If all tabs fit, show them all
        if total_width <= available_width {
            let tabs = Tabs::new(all_titles)
                .block(Block::default().borders(Borders::ALL).title("Sections"))
                .select(selected)
                .style(Style::default().fg(self.theme.text))
                .highlight_style(
                    Style::default()
                        .fg(self.theme.primary)
                        .add_modifier(Modifier::BOLD),
                );

            frame.render_widget(tabs, area);
            return;
        }

        // Need to scroll - calculate viewport to center selected tab
        let selected_width = tab_widths[selected];

        // Try to center selected tab
        let mut start_idx = 0;
        let mut end_idx = all_titles.len();

        // Calculate how much space before and after selected tab
        let before_width = tab_widths[..selected].iter().sum::<usize>();
        let after_width = tab_widths[selected + 1..].iter().sum::<usize>();

        // If selected + content before/after exceeds available width, trim from edges
        if selected_width + before_width + after_width > available_width {
            // Start from selected and grow outward
            let mut viewport_width = selected_width;
            let mut left = selected;
            let mut right = selected + 1;

            // Try to balance left and right, prioritizing centering
            while viewport_width < available_width && (left > 0 || right < all_titles.len()) {
                let can_add_left =
                    left > 0 && viewport_width + tab_widths[left - 1] <= available_width;
                let can_add_right = right < all_titles.len()
                    && viewport_width + tab_widths[right] <= available_width;

                // Prefer adding to the side with more content to keep centered
                let left_has_more = left > all_titles.len() - right;

                if can_add_left && (left_has_more || !can_add_right) {
                    left -= 1;
                    viewport_width += tab_widths[left];
                } else if can_add_right {
                    viewport_width += tab_widths[right];
                    right += 1;
                } else {
                    break;
                }
            }

            start_idx = left;
            end_idx = right;
        }

        // Build visible titles
        let visible_titles: Vec<String> = all_titles[start_idx..end_idx].to_vec();
        let adjusted_selected = selected - start_idx;

        // Add scroll indicators
        let title = if start_idx > 0 && end_idx < all_titles.len() {
            "Sections ← ··· →"
        } else if start_idx > 0 {
            "Sections ←"
        } else if end_idx < all_titles.len() {
            "Sections →"
        } else {
            "Sections"
        };

        let tabs = Tabs::new(visible_titles)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(title.to_string()),
            )
            .select(adjusted_selected)
            .style(Style::default().fg(self.theme.text))
            .highlight_style(
                Style::default()
                    .fg(self.theme.primary)
                    .add_modifier(Modifier::BOLD),
            );

        frame.render_widget(tabs, area);
    }

    fn render_content(&mut self, frame: &mut Frame, area: Rect) {
        let section_data = self
            .get_current_section()
            .map(|s| (s.id.clone(), s.title.clone(), s.fields.clone()));

        if let Some((section_id, section_title, fields)) = section_data {
            let mut items: Vec<ListItem> = Vec::new();
            let mut current_subsection: Option<String> = None;
            let mut field_to_visual_map: Vec<usize> = Vec::new(); // Maps field index to visual list index

            for (field_idx, field) in fields.iter().enumerate() {
                // Add subsection header if changed
                if field.subsection.as_ref() != current_subsection.as_ref() {
                    if let Some(ref subsec) = field.subsection {
                        // Add spacing before subsection (except first)
                        if !items.is_empty() {
                            items.push(ListItem::new(Line::from("")));
                        }

                        // Add subsection header
                        let header = Line::from(vec![
                            Span::styled("━━━ ", Style::default().fg(self.theme.text_dim)),
                            Span::styled(
                                subsec,
                                Style::default()
                                    .fg(self.theme.secondary)
                                    .add_modifier(Modifier::BOLD),
                            ),
                            Span::styled(
                                " ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━",
                                Style::default().fg(self.theme.text_dim),
                            ),
                        ]);
                        items.push(ListItem::new(header));
                        current_subsection = Some(subsec.clone());
                    }
                }

                // Render field
                let field_key = format!("{}.{}", section_id, field.id);
                let value_display = self.get_value_display(&field_key, field);

                let is_focused = field_idx == self.current_field && !self.edit_mode;
                let is_editing = self.edit_mode && self.active_field.as_ref() == Some(&field_key);

                let style = if is_editing {
                    Style::default()
                        .fg(self.theme.primary)
                        .add_modifier(Modifier::BOLD)
                } else if is_focused {
                    Style::default().fg(self.theme.warning)
                } else {
                    Style::default().fg(self.theme.text)
                };

                let content = Line::from(vec![
                    Span::styled(
                        format!("{}: ", field.label),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(value_display, style),
                ]);

                items.push(ListItem::new(content));

                // Record mapping: field_idx -> visual index (after adding field to list)
                field_to_visual_map.push(items.len() - 1);
            }

            // Update list_state to point to the visual index of current field
            let visual_index = field_to_visual_map
                .get(self.current_field)
                .copied()
                .unwrap_or(0);
            self.list_state.select(Some(visual_index));

            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(format!(
                    "{} (↑↓ navigate, Enter edit, Space toggle)",
                    section_title
                )))
                .highlight_style(
                    Style::default()
                        .bg(self.theme.highlight_bg)
                        .fg(self.theme.highlight_fg)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("» ");

            frame.render_stateful_widget(list, area, &mut self.list_state);

            // Render active widget if editing
            if self.edit_mode {
                if let Some(field_key) = &self.active_field {
                    if let Some(widget) = self.active_widgets.get(field_key) {
                        // Use the visual index for positioning
                        let visual_pos = field_to_visual_map
                            .get(self.current_field)
                            .copied()
                            .unwrap_or(0);
                        let widget_y = area.y + 2 + visual_pos as u16;
                        let widget_area = Rect {
                            x: area.x + 1,
                            y: widget_y,
                            width: area.width.saturating_sub(2),
                            height: 3.min(area.height.saturating_sub(widget_y - area.y)),
                        };

                        // Clear the area first for non-dropdown widgets to prevent transparency
                        // Dropdowns handle their own Clear widget and popup rendering
                        if let Some(field) = self.get_current_field() {
                            use crate::schema::UIWidget;
                            match field.ui_widget {
                                UIWidget::Dropdown | UIWidget::DropdownSearchable => {
                                    // Dropdowns render their own popup with Clear
                                }
                                _ => {
                                    // Other widgets need Clear to have opaque background
                                    use ratatui::widgets::Clear;
                                    frame.render_widget(Clear, widget_area);
                                }
                            }
                        }

                        // Render widget at the specific field position
                        widget.render(frame, widget_area, true, &self.theme);
                    }
                }
            }
        }
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect) {
        let mut help_spans = vec![
            Span::styled("Tab/←→", Style::default().fg(self.theme.primary)),
            Span::raw(" sections  "),
            Span::styled("↑↓", Style::default().fg(self.theme.primary)),
            Span::raw(" fields  "),
            Span::styled("Enter", Style::default().fg(self.theme.primary)),
            Span::raw(" edit  "),
        ];

        // Add 'e' for external editor if current field is a path
        if let Some(field) = self.get_current_field() {
            if matches!(field.field_type, crate::schema::FieldType::Path { .. }) && !self.edit_mode
            {
                help_spans.push(Span::styled("e", Style::default().fg(self.theme.primary)));
                help_spans.push(Span::raw(" $EDITOR  "));
            }
        }

        help_spans.push(Span::styled("q", Style::default().fg(self.theme.primary)));
        help_spans.push(Span::raw(" quit"));

        let mut lines = vec![Line::from(help_spans)];

        if let Some(msg) = &self.message {
            lines.push(Line::from(vec![
                Span::styled("Status: ", Style::default().fg(self.theme.success)),
                Span::raw(msg),
            ]));
        }

        // Show field description
        if let Some(field) = self.get_current_field() {
            lines.push(Line::from(vec![
                Span::styled("Help: ", Style::default().fg(self.theme.secondary)),
                Span::styled(&field.description, Style::default().fg(self.theme.text)),
            ]));
        }

        let footer =
            Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title("Controls"));

        frame.render_widget(footer, area);
    }

    fn get_value_display(&self, key: &str, field: &SchemaField) -> String {
        if let Some(value) = self.values.get(key) {
            match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => if *b { "✓ true" } else { "✗ false" }.to_string(),
                _ => value.to_string(),
            }
        } else {
            // Show default
            match &field.field_type {
                FieldType::String { default, .. } => default.clone().unwrap_or_default(),
                FieldType::Number { default, .. } => {
                    default.map(|n| n.to_string()).unwrap_or_default()
                }
                FieldType::Boolean { default } => {
                    if *default { "✓ true" } else { "✗ false" }.to_string()
                }
                FieldType::Enum { default, .. } => default.clone().unwrap_or_default(),
                _ => String::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{SchemaParser, SchemaTUIBuilder};
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;
    use tempfile::TempDir;

    const SCHEMA: &str = r#"{
        "version": "1.0",
        "sections": [
            {
                "id": "general",
                "title": "General",
                "fields": [
                    { "id": "enabled", "label": "Enabled", "description": "Toggle", "type": "boolean", "default": true, "ui_widget": "toggle" },
                    { "id": "name", "label": "Name", "description": "Text", "type": "string", "default": "" },
                    { "id": "size", "label": "Size", "description": "Whole number", "type": "number", "default": 1, "ui_widget": "number_input" },
                    { "id": "ratio", "label": "Ratio", "description": "Decimal", "type": "float", "default": 1.0, "ui_widget": "number_input" },
                    { "id": "device", "label": "Device", "description": "Choice", "type": "enum", "options_source": { "type": "static", "values": [] }, "ui_widget": "dropdown" },
                    { "id": "file", "label": "File", "description": "Path", "type": "path", "default": "" }
                ]
            },
            {
                "id": "app_styles",
                "title": "App styles",
                "fields": [
                    { "id": "overrides", "label": "Overrides", "description": "Text", "type": "string", "default": "" }
                ]
            }
        ]
    }"#;

    const ENABLED: usize = 0;
    const NAME: usize = 1;
    const SIZE: usize = 2;
    const RATIO: usize = 3;
    const DEVICE: usize = 4;
    const FILE: usize = 5;

    struct Screen {
        tui: SchemaTUI,
        path: PathBuf,
        _dir: TempDir,
    }

    impl Screen {
        fn open(config: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("config.toml");
            std::fs::write(&path, config).unwrap();
            let tui = SchemaTUIBuilder::new()
                .schema(SchemaParser::from_string(SCHEMA).unwrap())
                .config_file(&path)
                .unwrap()
                .build()
                .unwrap();
            Self {
                tui,
                path,
                _dir: dir,
            }
        }

        fn focus(&mut self, field: usize) {
            for _ in 0..field {
                self.press(KeyCode::Down);
            }
        }

        fn press(&mut self, code: KeyCode) {
            self.tui
                .handle_key(KeyEvent::new(code, KeyModifiers::NONE))
                .unwrap();
        }

        fn text(&mut self) -> String {
            let mut terminal = Terminal::new(TestBackend::new(140, 40)).unwrap();
            terminal.draw(|frame| self.tui.render(frame)).unwrap();
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect()
        }

        fn file(&self) -> String {
            std::fs::read_to_string(&self.path).unwrap()
        }
    }

    #[test]
    fn saving_one_setting_leaves_every_other_line_of_the_file_alone() {
        let config = r#"# a note at the top
[general]
enabled = true # keep this note
name = { first = "a", last = "b" }
size = 2.5
ratio = 2024-05-01T10:00:00Z
device = ["one", "two"]
file = 'C:\temp\new'
extra = "not in the schema"

[app_styles.overrides]
obsidian = "editor"
"com.apple.Notes" = "chat"

[modules.kitty]
limit = 3

[[rules]]
match = "x"
"#;
        let mut screen = Screen::open(config);

        screen.press(KeyCode::Char(' '));

        assert_eq!(
            screen.file(),
            config.replace("enabled = true", "enabled = false")
        );
    }

    #[test]
    fn a_table_with_a_dotted_key_survives_a_save() {
        let config =
            "[general]\nenabled = true\n\n[app_styles.overrides]\n\"com.apple.Notes\" = \"chat\"\n";
        for _ in 0..32 {
            let mut screen = Screen::open(config);

            screen.press(KeyCode::Char(' '));

            assert_eq!(
                screen.file(),
                config.replace("enabled = true", "enabled = false")
            );
        }
    }

    #[test]
    fn a_setting_missing_from_the_file_is_added_beside_an_existing_table() {
        let mut screen = Screen::open("[general.name]\nfirst = \"a\"\n");

        screen.press(KeyCode::Char(' '));

        let saved: toml::Value = toml::from_str(&screen.file()).unwrap();
        assert_eq!(
            saved,
            toml::from_str("[general]\nenabled = false\nname = { first = \"a\" }\n").unwrap()
        );
    }

    #[test]
    fn a_value_that_does_not_fit_its_field_cannot_be_opened_for_editing() {
        for (field, value) in [
            (ENABLED, "\"yes\""),
            (NAME, "{ first = \"a\" }"),
            (NAME, "{}"),
            (NAME, "[1, 2]"),
            (NAME, "7"),
            (SIZE, "2.5"),
            (SIZE, "\"big\""),
            (RATIO, "inf"),
            (DEVICE, "[\"one\"]"),
            (FILE, "{ dir = \"a\" }"),
        ] {
            let id = ["enabled", "name", "size", "ratio", "device", "file"][field];
            let config = format!("[general]\n{id} = {value}\n");
            let mut screen = Screen::open(&config);
            screen.focus(field);

            screen.press(KeyCode::Enter);
            screen.press(KeyCode::Enter);

            assert_eq!(screen.file(), config);
            assert!(
                screen
                    .text()
                    .contains(&format!("general.{id} cannot be edited here")),
                "{config}"
            );
        }
    }

    #[test]
    fn the_external_editor_does_not_open_a_value_that_is_not_text() {
        let config = "[general]\nfile = { dir = \"a\" }\n";
        let mut screen = Screen::open(config);
        screen.focus(FILE);

        screen.press(KeyCode::Char('e'));

        assert_eq!(screen.file(), config);
        assert!(screen.text().contains("general.file cannot be edited here"));
    }

    #[test]
    fn confirming_a_field_without_a_change_keeps_the_file() {
        let config = "[general]\nname = 2024-05-01\n";
        let mut screen = Screen::open(config);
        screen.focus(NAME);

        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Enter);

        assert_eq!(screen.file(), config);
    }

    #[test]
    fn an_unfinished_number_is_not_saved_as_text() {
        let config = "[general]\nsize = 4\n";
        let mut screen = Screen::open(config);
        screen.focus(SIZE);

        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Backspace);
        assert_eq!(screen.file(), config);

        screen.press(KeyCode::Char('8'));
        screen.press(KeyCode::Enter);
        assert_eq!(screen.file(), "[general]\nsize = 8\n");
    }

    #[test]
    fn typed_text_is_saved_only_when_it_is_confirmed() {
        for (field, before, after) in [
            (NAME, "name = \"/tmp/a\"", "name = \"/tmp/7\""),
            (FILE, "file = \"/tmp/a\"", "file = \"/tmp/7\""),
            (SIZE, "size = 41", "size = 47"),
            (RATIO, "ratio = 0.2", "ratio = 0.7"),
        ] {
            let config = format!("[general]\n{before}\n");
            for (end, saved) in [(KeyCode::Esc, before), (KeyCode::Enter, after)] {
                let mut screen = Screen::open(&config);
                screen.focus(field);

                screen.press(KeyCode::Enter);
                screen.press(KeyCode::Backspace);
                screen.press(KeyCode::Char('7'));
                assert_eq!(screen.file(), config);
                screen.press(end);

                assert_eq!(screen.file(), format!("[general]\n{saved}\n"));
            }
        }
    }

    #[test]
    fn a_cancelled_edit_starts_again_from_the_saved_value() {
        let config = "[general]\nname = \"a\"\n";
        let mut screen = Screen::open(config);
        screen.focus(NAME);

        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Char('b'));
        screen.press(KeyCode::Esc);
        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Enter);

        assert_eq!(screen.file(), config);
    }

    #[test]
    fn an_empty_list_of_choices_does_not_erase_the_value() {
        let config = "[general]\ndevice = \"usb\"\n";
        let mut screen = Screen::open(config);
        screen.focus(DEVICE);

        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Enter);

        assert_eq!(screen.file(), config);
    }

    #[test]
    fn text_with_quotes_and_backslashes_reads_back_the_same() {
        let mut screen = Screen::open("[general]\nname = 'a\\'\n");
        screen.focus(NAME);

        screen.press(KeyCode::Enter);
        screen.press(KeyCode::Char('"'));
        screen.press(KeyCode::Enter);

        let saved: toml::Value = toml::from_str(&screen.file()).unwrap();
        assert_eq!(saved["general"]["name"].as_str(), Some("a\\\""));
    }

    #[test]
    fn a_file_that_stopped_parsing_is_reported_and_not_overwritten() {
        let mut screen = Screen::open("[general]\nenabled = true\n");
        std::fs::write(&screen.path, "[general\n").unwrap();

        screen.press(KeyCode::Char(' '));

        assert_eq!(screen.file(), "[general\n");
        assert!(screen.text().contains("Could not save general.enabled"));
    }
}
