#![allow(
    clippy::cast_precision_loss,
    reason = "toolbar row, item, and short label counts are strictly bounded"
)]

use cookie_cutter_core::{GlobalLogical, Point, Rect, ToolKind, ZOrderDirection};

use super::EditorFinalizeAction;

const OUTER_MARGIN: f64 = 12.0;
const PANEL_PADDING: f64 = 8.0;
const BUTTON_GAP: f64 = 4.0;
const GROUP_GAP: f64 = 6.0;
const BUTTON_HEIGHT: f64 = 30.0;
const LABEL_ADVANCE: f64 = 12.0;
const LABEL_PADDING: f64 = 16.0;
const MINIMUM_CONTENT_WIDTH: f64 = 56.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ToolbarItem {
    Tool(ToolKind),
    ZOrder(ZOrderDirection),
    Action(EditorFinalizeAction),
}

impl ToolbarItem {
    pub(super) const fn label(self) -> &'static [u8] {
        match self {
            Self::Tool(ToolKind::Region) => b"REG",
            Self::Tool(ToolKind::Pointer) => b"PTR",
            Self::Tool(ToolKind::Pencil) => b"PEN",
            Self::Tool(ToolKind::Brush) => b"BRU",
            Self::Tool(ToolKind::Rectangle) => b"RECT",
            Self::Tool(ToolKind::Ellipse) => b"ELL",
            Self::Tool(ToolKind::Arrow) => b"ARR",
            Self::Tool(ToolKind::Step) => b"STEP",
            Self::Tool(ToolKind::Text) => b"TEXT",
            Self::Tool(ToolKind::Highlight) => b"LIGHT",
            Self::Tool(ToolKind::BlurHighlight) => b"BLIGHT",
            Self::Tool(ToolKind::Blur) => b"BLUR",
            Self::Tool(ToolKind::SmartCensor) => b"CENS",
            Self::Tool(ToolKind::Pixelate) => b"PIX",
            Self::Tool(ToolKind::StrongBlur) => b"SBLR",
            Self::Tool(ToolKind::StrongPixelate) => b"SPIX",
            Self::Tool(ToolKind::Eraser) => b"ERA",
            Self::ZOrder(ZOrderDirection::Forward) => b"FWD",
            Self::ZOrder(ZOrderDirection::Backward) => b"BACK",
            Self::ZOrder(ZOrderDirection::Front) => b"FRONT",
            Self::ZOrder(ZOrderDirection::Back) => b"BOTTOM",
            Self::Action(EditorFinalizeAction::Copy) => b"COPY",
            Self::Action(EditorFinalizeAction::Save | EditorFinalizeAction::SaveRegions) => b"SAVE",
            Self::Action(EditorFinalizeAction::Pin | EditorFinalizeAction::PinRegions) => b"PIN",
            Self::Action(
                EditorFinalizeAction::SendToPantry | EditorFinalizeAction::SendRegionsToPantry,
            ) => b"PANTRY",
        }
    }
}

const ACTION_ITEMS: [ToolbarItem; 5] = [
    ToolbarItem::Action(EditorFinalizeAction::Copy),
    ToolbarItem::Action(EditorFinalizeAction::Save),
    ToolbarItem::Action(EditorFinalizeAction::Pin),
    ToolbarItem::ZOrder(ZOrderDirection::Backward),
    ToolbarItem::ZOrder(ZOrderDirection::Forward),
];

const TOOL_ITEMS: [ToolbarItem; 17] = [
    ToolbarItem::Tool(ToolKind::Region),
    ToolbarItem::Tool(ToolKind::Pointer),
    ToolbarItem::Tool(ToolKind::Pencil),
    ToolbarItem::Tool(ToolKind::Brush),
    ToolbarItem::Tool(ToolKind::Rectangle),
    ToolbarItem::Tool(ToolKind::Ellipse),
    ToolbarItem::Tool(ToolKind::Arrow),
    ToolbarItem::Tool(ToolKind::Step),
    ToolbarItem::Tool(ToolKind::Text),
    ToolbarItem::Tool(ToolKind::Highlight),
    ToolbarItem::Tool(ToolKind::BlurHighlight),
    ToolbarItem::Tool(ToolKind::SmartCensor),
    ToolbarItem::Tool(ToolKind::Blur),
    ToolbarItem::Tool(ToolKind::StrongBlur),
    ToolbarItem::Tool(ToolKind::Pixelate),
    ToolbarItem::Tool(ToolKind::StrongPixelate),
    ToolbarItem::Tool(ToolKind::Eraser),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ToolbarButton {
    pub(super) item: ToolbarItem,
    pub(super) bounds: Rect<GlobalLogical>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ToolbarLayout {
    pub(super) panel: Rect<GlobalLogical>,
    pub(super) buttons: Vec<ToolbarButton>,
}

impl ToolbarLayout {
    pub(super) fn for_output(output: Rect<GlobalLogical>) -> Self {
        let maximum_content_width =
            (output.width() - 2.0 * (OUTER_MARGIN + PANEL_PADDING)).max(MINIMUM_CONTENT_WIDTH);
        let action_rows = rows_for(&ACTION_ITEMS, maximum_content_width);
        let tool_rows = rows_for(&TOOL_ITEMS, maximum_content_width);
        let panel_content_width = action_rows
            .iter()
            .chain(&tool_rows)
            .map(|row| row_width(row))
            .fold(0.0_f64, f64::max);
        let row_count = action_rows.len() + tool_rows.len();
        let content_height = row_count as f64 * BUTTON_HEIGHT
            + (row_count.saturating_sub(1) as f64 * BUTTON_GAP)
            + GROUP_GAP;
        let panel_width = panel_content_width + 2.0 * PANEL_PADDING;
        let panel_height = content_height + 2.0 * PANEL_PADDING;
        let panel_x = output.min.x + (output.width() - panel_width) / 2.0;
        let panel_y = output.min.y + OUTER_MARGIN;
        let panel = Rect::from_xywh(panel_x, panel_y, panel_width, panel_height)
            .expect("finite positive toolbar dimensions");

        let mut buttons = Vec::with_capacity(ACTION_ITEMS.len() + TOOL_ITEMS.len());
        let mut y = panel_y + PANEL_PADDING;
        append_rows(&mut buttons, &action_rows, panel, &mut y);
        y += GROUP_GAP;
        append_rows(&mut buttons, &tool_rows, panel, &mut y);
        Self { panel, buttons }
    }

    pub(super) fn hit_test(&self, point: Point<GlobalLogical>) -> Option<ToolbarItem> {
        self.buttons
            .iter()
            .find(|button| button.bounds.contains(point))
            .map(|button| button.item)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ToolbarVisualState {
    pub(super) hovered: Option<ToolbarItem>,
    pub(super) pressed: Option<ToolbarItem>,
    pub(super) active_tool: ToolKind,
}

fn rows_for(items: &[ToolbarItem], maximum_width: f64) -> Vec<Vec<ToolbarItem>> {
    let mut rows = vec![Vec::new()];
    let mut width = 0.0;
    for item in items.iter().copied() {
        let button_width = item_width(item);
        let proposed = if rows.last().is_some_and(Vec::is_empty) {
            button_width
        } else {
            width + BUTTON_GAP + button_width
        };
        if proposed > maximum_width && rows.last().is_some_and(|row| !row.is_empty()) {
            rows.push(Vec::new());
            width = button_width;
        } else {
            width = proposed;
        }
        rows.last_mut()
            .expect("at least one toolbar row")
            .push(item);
    }
    rows
}

fn row_width(row: &[ToolbarItem]) -> f64 {
    row.iter().copied().map(item_width).sum::<f64>()
        + row.len().saturating_sub(1) as f64 * BUTTON_GAP
}

fn item_width(item: ToolbarItem) -> f64 {
    item.label().len() as f64 * LABEL_ADVANCE + LABEL_PADDING
}

fn append_rows(
    target: &mut Vec<ToolbarButton>,
    rows: &[Vec<ToolbarItem>],
    panel: Rect<GlobalLogical>,
    y: &mut f64,
) {
    for row in rows {
        let mut x = panel.min.x + (panel.width() - row_width(row)) / 2.0;
        for item in row.iter().copied() {
            let width = item_width(item);
            target.push(ToolbarButton {
                item,
                bounds: Rect::from_xywh(x, *y, width, BUTTON_HEIGHT)
                    .expect("finite positive toolbar button dimensions"),
            });
            x += width + BUTTON_GAP;
        }
        *y += BUTTON_HEIGHT + BUTTON_GAP;
    }
}

#[cfg(test)]
mod tests {
    use cookie_cutter_core::{GlobalLogical, Point, Rect, ToolKind, ZOrderDirection};

    use super::{TOOL_ITEMS, ToolbarItem, ToolbarLayout};

    #[test]
    fn every_tool_and_action_has_one_non_overlapping_hit_target() {
        let output = Rect::<GlobalLogical>::from_xywh(1_920.0, -200.0, 1_280.0, 720.0).unwrap();
        let layout = ToolbarLayout::for_output(output);
        assert_eq!(layout.buttons.len(), 22);
        for (index, button) in layout.buttons.iter().enumerate() {
            let center = Point::new(
                f64::midpoint(button.bounds.min.x, button.bounds.max.x),
                f64::midpoint(button.bounds.min.y, button.bounds.max.y),
            );
            assert_eq!(layout.hit_test(center), Some(button.item));
            assert!(layout.panel.intersection(button.bounds).is_some());
            assert!(
                layout.buttons[index + 1..]
                    .iter()
                    .all(|other| !button.bounds.intersects(other.bounds))
            );
        }
        for item in TOOL_ITEMS {
            assert_eq!(
                layout
                    .buttons
                    .iter()
                    .filter(|button| button.item == item)
                    .count(),
                1
            );
        }
        for direction in [ZOrderDirection::Backward, ZOrderDirection::Forward] {
            assert_eq!(
                layout
                    .buttons
                    .iter()
                    .filter(|button| button.item == ToolbarItem::ZOrder(direction))
                    .count(),
                1
            );
        }
    }

    #[test]
    fn effect_tools_follow_the_ui_toolbar_order() {
        assert_eq!(
            TOOL_ITEMS[8..16],
            [
                ToolbarItem::Tool(ToolKind::Text),
                ToolbarItem::Tool(ToolKind::Highlight),
                ToolbarItem::Tool(ToolKind::BlurHighlight),
                ToolbarItem::Tool(ToolKind::SmartCensor),
                ToolbarItem::Tool(ToolKind::Blur),
                ToolbarItem::Tool(ToolKind::StrongBlur),
                ToolbarItem::Tool(ToolKind::Pixelate),
                ToolbarItem::Tool(ToolKind::StrongPixelate),
            ]
        );
    }

    #[test]
    fn narrow_outputs_wrap_without_changing_item_order() {
        let wide = ToolbarLayout::for_output(
            Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 1_920.0, 1_080.0).unwrap(),
        );
        let narrow = ToolbarLayout::for_output(
            Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 320.0, 1_080.0).unwrap(),
        );
        assert!(narrow.panel.height() > wide.panel.height());
        assert_eq!(
            wide.buttons
                .iter()
                .map(|button| button.item)
                .collect::<Vec<_>>(),
            narrow
                .buttons
                .iter()
                .map(|button| button.item)
                .collect::<Vec<_>>()
        );
        assert_eq!(narrow.buttons[5].item, ToolbarItem::Tool(ToolKind::Region));
    }

    #[test]
    fn half_open_edges_choose_at_most_one_button() {
        let layout = ToolbarLayout::for_output(
            Rect::<GlobalLogical>::from_xywh(0.0, 0.0, 800.0, 600.0).unwrap(),
        );
        let first = layout.buttons[0];
        assert_eq!(
            layout.hit_test(Point::new(first.bounds.max.x, first.bounds.min.y)),
            None
        );
    }
}
