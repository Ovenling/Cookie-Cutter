//! Settings transactions, coalescing a continuous drag or typing sequence.
use egui::Id;
use toml::Value;

struct Change {
    before: Value,
    after: Value,
}

#[derive(Default)]
pub struct History {
    undo: Vec<Change>,
    redo: Vec<Change>,
    group: Option<Id>,
    edited_at: f64,
}
impl History {
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn end_group(&mut self) {
        self.group = None;
    }
    /// A focused text edit is one transaction, including slow repaints and its commit.
    pub fn keep_group_alive(&mut self, group: Id, now: f64) {
        if self.group == Some(group) {
            self.edited_at = now;
        }
    }
    pub fn record(&mut self, before: Value, after: &Value, group: Option<Id>, now: f64) {
        if &before == after {
            return;
        }
        let continuing = group.is_some() && self.group == group && now - self.edited_at < 0.6;
        if continuing && let Some(change) = self.undo.last_mut() {
            change.after = after.clone();
        } else {
            if self.undo.len() == 200 {
                self.undo.remove(0);
            }
            self.undo.push(Change {
                before,
                after: after.clone(),
            });
        }
        self.redo.clear();
        self.group = group;
        self.edited_at = now;
    }
    pub fn undo(&mut self, current: &mut Value) {
        if let Some(change) = self.undo.pop() {
            // Apply reloads effective values, including inherited fields. Keep
            // the actual edit for Redo so removals remain removals after saving.
            restore(current, &change.after, &change.before);
            self.redo.push(change);
        }
        self.end_group();
    }
    pub fn redo(&mut self, current: &mut Value) {
        if let Some(change) = self.redo.pop() {
            restore(current, &change.before, &change.after);
            self.undo.push(change);
        }
        self.end_group();
    }
}

/// Restore only this transaction's edits. Saving can refresh inherited values;
/// later edits to other fields must not turn those values into user overrides.
fn restore(current: &mut Value, before: &Value, after: &Value) {
    if before == after {
        return;
    }
    match (current, before, after) {
        (Value::Table(current), Value::Table(before), Value::Table(after)) => {
            for key in before.keys().filter(|key| !after.contains_key(*key)) {
                current.remove(key);
            }
            for (key, value) in after {
                if before.get(key) == Some(value) {
                    continue;
                }
                if let Some(previous) = before.get(key) {
                    let target = current
                        .entry(key.clone())
                        .or_insert_with(|| Value::Table(Default::default()));
                    restore(target, previous, value);
                } else {
                    current.insert(key.clone(), value.clone());
                }
            }
        }
        (current, _, after) => *current = after.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn value(number: i64) -> Value {
        Value::Integer(number)
    }
    #[test]
    fn undo_redo_restores_both_axes_and_independent_profiles() {
        let original: Value = toml::from_str("[tools.text]\nalignment='left'\nvertical_alignment='top'\n[profiles.3.text]\nfont_size=24.0").unwrap();
        let mut current = original.clone();
        let mut history = History::default();
        current["tools"]["text"]["alignment"] = Value::String("center".into());
        current["tools"]["text"]["vertical_alignment"] = Value::String("middle".into());
        history.record(original.clone(), &current, None, 0.);
        let centered = current.clone();
        current["profiles"]["3"]["text"]["font_size"] = Value::Float(32.);
        history.record(centered.clone(), &current, None, 1.);
        let final_state = current.clone();
        history.undo(&mut current);
        assert_eq!(current, centered);
        history.undo(&mut current);
        assert_eq!(current, original);
        history.redo(&mut current);
        history.redo(&mut current);
        assert_eq!(current, final_state);
    }
    #[test]
    fn continuous_edit_is_one_step_but_new_field_and_pause_are_separate() {
        let mut history = History::default();
        let mut current = value(1);
        history.record(value(0), &current, Some(Id::new("size")), 0.);
        current = value(2);
        history.record(value(1), &current, Some(Id::new("size")), 0.1);
        current = value(3);
        history.record(value(2), &current, Some(Id::new("size")), 1.);
        current = value(4);
        history.record(value(3), &current, Some(Id::new("opacity")), 1.1);
        history.undo(&mut current);
        assert_eq!(current, value(3));
        history.undo(&mut current);
        assert_eq!(current, value(2));
        history.undo(&mut current);
        assert_eq!(current, value(0));
    }
    #[test]
    fn fresh_edit_after_undo_clears_redo() {
        let mut history = History::default();
        let mut current = value(1);
        history.record(value(0), &current, None, 0.);
        history.undo(&mut current);
        history.record(current.clone(), &value(2), None, 1.);
        assert!(!history.can_redo());
    }
}
