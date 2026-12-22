//! 目（表示・非表示）のアイコンを押したままなぞるドラッグの共通部分。最初に押した行の目の反対の表示を
//! 通り過ぎた行へ当てる（隠すドラッグなら隠すだけ、見せるドラッグなら見せるだけ。各行を裏返すのではない）。

use egui::{Pos2, Rect};

/// なぞっている最中の状態: 通り過ぎた行へ当てる表示と、前のフレームのポインタ位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyePaint {
    /// 通り過ぎた行に当てる表示（最初に押した行の、切り替えたあとの表示）。
    pub visible: bool,
    /// 前のフレームのポインタ位置（一覧の縦の通り道を求める）。
    pub last: Pos2,
}

/// 目の列の横の範囲（一覧の左端から。目は左端 + 4 に幅 24。少し余裕を持たせる）。
fn in_eye_column(list: Rect, x: f32) -> bool {
    (list.left() + 1.0..=list.left() + 31.0).contains(&x)
}

/// ポインタが今フレームで目の列をなぞった縦の範囲（小さい方, 大きい方）を返す。列の外・一覧の外にいる
/// フレームは None（前の位置は覚え直すので、列へ戻ったときに間の行を跨いだ扱いにしない）。
pub fn advance(paint: &mut EyePaint, list: Rect, pointer: Option<Pos2>) -> Option<(f32, f32)> {
    let pos = pointer?;
    let prev = paint.last;
    let prev_inside =
        in_eye_column(list, prev.x) && prev.y >= list.top() && prev.y <= list.bottom();
    paint.last = pos;
    let inside = in_eye_column(list, pos.x) && pos.y >= list.top() && pos.y <= list.bottom();
    if !inside {
        return None;
    }
    if prev_inside {
        Some((prev.y.min(pos.y), prev.y.max(pos.y)))
    } else {
        Some((pos.y, pos.y))
    }
}
