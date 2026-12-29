use std::rc::Rc;

use gpui_kit::{
    canvas, div, fill, point, px, rgb, size, white, Bounds, IntoElement, ParentElement as _,
    Styled as _,
};
use risuko_core::share_service::{generate_qr_matrix, QrMatrix};

use crate::ui::spacing::{inset, radius};

const SIDE: f32 = 168.;

pub(super) fn matrix(url: &str) -> Option<Rc<QrMatrix>> {
    generate_qr_matrix(url).ok().map(Rc::new)
}

// Black on white in every theme, or a camera cannot read it
pub(super) fn picture(qr: Rc<QrMatrix>) -> impl IntoElement {
    let cell = (SIDE / qr.width.max(1) as f32).floor().max(2.);
    let side = px(cell * qr.width as f32);
    div()
        .p(inset::WELL)
        .rounded(radius::CONTROL)
        .bg(white())
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, (), window, _| {
                    for (row, modules) in qr.modules.chunks(qr.width.max(1)).enumerate() {
                        let mut column = 0;
                        for run in modules.chunk_by(|a, b| a == b) {
                            if run.first() == Some(&true) {
                                let corner = point(px(column as f32 * cell), px(row as f32 * cell));
                                let run = size(px(run.len() as f32 * cell), px(cell));
                                let dark = rgb(0x111111);
                                window.paint_quad(fill(
                                    Bounds::new(bounds.origin + corner, run),
                                    dark,
                                ));
                            }
                            column += run.len();
                        }
                    }
                },
            )
            .w(side)
            .h(side),
        )
}
