//! Drag and drop: what a drag carries, the ghost drawn under the pointer, and the icon grid's rubber-band selection.

use super::*;

/// One drag origin. The external payload resolver needs the path plus
/// whether it is a directory, so the platform drag advertises both.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DragEntry {
    pub(crate) path: PathBuf,
    pub(crate) is_dir: bool,
}

/// A sidebar place row being dragged to a new position.
#[derive(Clone)]
pub(super) struct PlaceDrag(pub(super) PathBuf);

pub(super) struct Ghost {
    pub(super) name: String,
    pub(super) position: Point<Pixels>,
}

/// Marker payload for the icon-grid rubber band drag.
pub(super) struct RubberSelect;

/// The drag ghost for a rubber band: nothing, the band itself is the
/// feedback.
pub(super) struct RubberGhost;

impl Render for RubberGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .pl(self.position.x - px(60.))
            .pt(self.position.y - px(16.))
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded_sm()
                    .bg(theme::ghost())
                    .text_color(rgb(0xffffff))
                    .text_size(px(13.))
                    .shadow_md()
                    .child(self.name.clone()),
            )
    }
}

impl Browser {
    /// Mouse up over the grid with a rubber band active: every cell
    /// intersecting the band becomes selected (union with the old
    /// selection when Ctrl was held). Cell geometry is pinned, so the
    /// layout math is exact.
    pub(super) fn finish_rubber(&mut self, cx: &mut Context<Self>) {
        let band = match (self.rubber_origin, self.rubber_current, self.rubber_bounds) {
            (Some(origin), Some(current), Some(bounds)) => Some((origin, current, bounds)),
            _ => None,
        };
        self.rubber_current = None;
        let Some((origin, current, bounds)) = band else {
            cx.notify();
            return;
        };

        let ctrl = self.rubber_ctrl;
        let scale = self.scale;
        let to_local = |p: Point<Pixels>| {
            (
                f32::from(p.x - bounds.origin.x),
                f32::from(p.y - bounds.origin.y),
            )
        };
        let (ax, ay) = to_local(origin);
        let (bx, by) = to_local(current);
        let (left, right) = if ax < bx { (ax, bx) } else { (bx, ax) };
        let (top, bottom) = if ay < by { (ay, by) } else { (by, ay) };

        let cell_w = 112. * scale;
        let cell_h = 116. * scale;
        let gap = 4. * scale;
        let pad = 8. * scale;
        let per_line = (((f32::from(bounds.size.width) - 2. * pad) / (cell_w + gap)).floor())
            .max(1.) as i32;
        // the band is in the viewport's coords; the cells live in
        // content coords, scrolled up by the handle's (negative)
        // offset. The band must read the same space, or a band drawn
        // below the first screen selects whatever the scrolled-away
        // rows wear.
        let scroll_y = f32::from(self.list_scroll.offset().y);

        let visible = self.visible_indices();
        let tab = self.tab_mut();
        if !ctrl {
            tab.selection.clear();
        }
        // with a filter on, the grid shows only visible entries and the
        // band selects their grid positions
        for (pos, &entry_ix) in visible.iter().enumerate() {
            let row = (pos as i32 / per_line) as f32;
            let col = (pos as i32 % per_line) as f32;
            let x0 = pad + col * (cell_w + gap);
            let y0 = pad + row * (cell_h + gap) + scroll_y;
            if x0 < right && x0 + cell_w > left && y0 < bottom && y0 + cell_h > top {
                tab.selection.insert(tab.entries[entry_ix].key.clone());
            }
        }
        cx.notify();
    }
}
