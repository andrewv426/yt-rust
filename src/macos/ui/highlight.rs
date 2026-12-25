use std::cell::{Cell, RefCell};

use objc2::rc::Retained;
use objc2_app_kit::{NSAppearanceCustomization, NSColor, NSTableView};
use objc2_foundation::{NSPoint, NSRect, ns_string};
use objc2_quartz_core::CALayer;

use super::motion::{
    add_fade, add_spring_point, add_spring_rect, presented_bounds, presented_opacity,
    presented_position, reduce_motion, without_implicit_actions,
};
use super::theme::{color_row_hover, color_row_selected, inset_rect, table_hovered_row};

// one layer per table that glides behind rows for hover and single selection
pub struct RowHighlight {
    layer: Retained<CALayer>,
    current_row: Cell<Option<isize>>,
    hovered_row: Cell<Option<isize>>,
    selection_row: Cell<Option<isize>>,
    visible: Cell<bool>,
    inset_x: Cell<f64>,
    inset_y: Cell<f64>,
}

impl RowHighlight {
    pub fn new(inset_x: f64, inset_y: f64, radius: f64) -> Self {
        let layer = CALayer::new();
        layer.setCornerRadius(radius);
        layer.setZPosition(-1.0);
        layer.setOpacity(0.0);
        Self {
            layer,
            current_row: Cell::new(None),
            hovered_row: Cell::new(None),
            selection_row: Cell::new(None),
            visible: Cell::new(false),
            inset_x: Cell::new(inset_x),
            inset_y: Cell::new(inset_y),
        }
    }

    pub fn set_insets(&self, inset_x: f64, inset_y: f64) {
        self.inset_x.set(inset_x);
        self.inset_y.set(inset_y);
    }

    pub fn hovered_row(&self) -> Option<isize> {
        self.hovered_row.get()
    }

    pub fn owns_selection(&self, row: isize) -> bool {
        self.visible.get() && self.selection_row.get() == Some(row)
    }

    pub fn refresh(&self, table: &NSTableView) -> (Option<isize>, Option<isize>) {
        let next_hovered = table_hovered_row(table);
        let prev_hovered = self.hovered_row.replace(next_hovered);
        self.sync(table, next_hovered);
        (prev_hovered, next_hovered)
    }

    pub fn clear(&self, table: &NSTableView) -> Option<isize> {
        let prev_hovered = self.hovered_row.replace(None);
        self.sync(table, None);
        prev_hovered
    }

    pub fn update_appearance(&self, table: &NSTableView) {
        let color = if self.selection_row.get().is_some() {
            color_row_selected()
        } else {
            color_row_hover()
        };
        set_layer_color(&self.layer, table, &color);
    }

    fn sync(&self, table: &NSTableView, hovered: Option<isize>) {
        self.attach(table);
        let selection = if hovered.is_none() {
            single_selected_row(table)
        } else {
            None
        };
        let target = hovered.or(selection);
        let target = target.filter(|&row| row >= 0 && row < table.numberOfRows());
        let rect = target.map(|row| inset_rect(table.rectOfRow(row), self.inset_x.get(), self.inset_y.get()));
        let valid_rect = rect.filter(|r| r.size.width > 0.0 && r.size.height > 0.0);

        let Some((row, rect)) = target.zip(valid_rect) else {
            self.selection_row.set(None);
            self.current_row.set(None);
            self.hide();
            return;
        };

        let is_selection = hovered.is_none() && selection == Some(row);
        self.selection_row.set(is_selection.then_some(row));
        let fill = if is_selection {
            color_row_selected()
        } else {
            color_row_hover()
        };
        set_layer_color(&self.layer, table, &fill);

        let target_bounds = NSRect::new(NSPoint::ZERO, rect.size);
        let target_pos = NSPoint::new(
            rect.origin.x + rect.size.width * 0.5,
            rect.origin.y + rect.size.height * 0.5,
        );

        let was_visible = self.visible.replace(true);
        let prev_row = self.current_row.replace(Some(row));
        let still = reduce_motion();

        let from_pos = presented_position(&self.layer);
        let from_bounds = presented_bounds(&self.layer);
        let from_opacity = presented_opacity(&self.layer);

        let pos_key = ns_string!("position");
        let bounds_key = ns_string!("bounds");
        let opacity_key = ns_string!("opacity");

        without_implicit_actions(|| {
            self.layer.setBounds(target_bounds);
            self.layer.setPosition(target_pos);
            self.layer.setOpacity(1.0);
        });

        if !was_visible || prev_row.is_none() {
            self.layer.removeAnimationForKey(pos_key);
            self.layer.removeAnimationForKey(bounds_key);
            if still {
                self.layer.removeAnimationForKey(opacity_key);
            } else {
                add_fade(&self.layer, from_opacity, 1.0);
            }
        } else if still {
            self.layer.removeAnimationForKey(pos_key);
            self.layer.removeAnimationForKey(bounds_key);
            self.layer.removeAnimationForKey(opacity_key);
        } else if prev_row != Some(row) || from_pos != target_pos || from_bounds != target_bounds {
            add_spring_point(&self.layer, pos_key, from_pos, target_pos);
            add_spring_rect(&self.layer, bounds_key, from_bounds, target_bounds);
            if from_opacity < 0.99 {
                add_fade(&self.layer, from_opacity, 1.0);
            }
        }
    }

    fn hide(&self) {
        if !self.visible.replace(false) {
            return;
        }
        let from_opacity = presented_opacity(&self.layer);
        let opacity_key = ns_string!("opacity");
        without_implicit_actions(|| {
            self.layer.setOpacity(0.0);
        });
        if reduce_motion() {
            self.layer.removeAnimationForKey(ns_string!("position"));
            self.layer.removeAnimationForKey(ns_string!("bounds"));
            self.layer.removeAnimationForKey(opacity_key);
        } else {
            add_fade(&self.layer, from_opacity, 0.0);
        }
    }

    fn attach(&self, table: &NSTableView) {
        table.setWantsLayer(true);
        let Some(root) = table.layer() else {
            return;
        };
        let attached = self
            .layer
            .superlayer()
            .is_some_and(|parent| Retained::as_ptr(&parent) == Retained::as_ptr(&root));
        if !attached {
            without_implicit_actions(|| {
                root.insertSublayer_atIndex(&self.layer, 0);
            });
        }
    }
}

fn single_selected_row(table: &NSTableView) -> Option<isize> {
    if table.numberOfSelectedRows() != 1 {
        return None;
    }
    let row = table.selectedRow();
    (row >= 0).then_some(row)
}

fn set_layer_color(layer: &CALayer, table: &NSTableView, color: &NSColor) {
    let cg = RefCell::new(None);
    let block = block2::StackBlock::new(|| {
        *cg.borrow_mut() = Some(color.CGColor());
    });
    table
        .effectiveAppearance()
        .performAsCurrentDrawingAppearance(&block);
    if let Some(cg) = cg.into_inner() {
        without_implicit_actions(|| {
            layer.setBackgroundColor(Some(&cg));
        });
    }
}
