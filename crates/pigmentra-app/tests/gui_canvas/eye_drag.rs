//! レイヤーの目のアイコンを押したままなぞって、通った行の表示をまとめて切り替える。
use crate::common;
use crate::common::drive::Drive;

use common::*;
use egui::Pos2;
use egui_kittest::kittest::Queryable;
use egui_kittest::Harness;
use pigmentra_app::newproject::NpAction;
use pigmentra_app::state::Action;
use pigmentra_app::PigmentraApp;

type H = Harness<'static, PigmentraApp>;

/// レイヤーの一覧の目の中心（上から順）。
fn eyes(h: &H) -> Vec<Pos2> {
    let mut v: Vec<Pos2> = ["非表示にする", "表示する"]
        .into_iter()
        .flat_map(|label| h.query_all_by_label(label).map(|n| n.rect().center()))
        .filter(|p| p.x > rx())
        .collect();
    v.sort_by(|a, b| a.y.total_cmp(&b.y));
    v
}

/// テクスチャセットの一覧の目の中心（上から順）。
fn set_eyes(h: &H) -> Vec<Pos2> {
    let mut v: Vec<Pos2> = ["隠す（3D ビューと Unity に見せない）", "見せる"]
        .into_iter()
        .flat_map(|label| h.query_all_by_label(label).map(|n| n.rect().center()))
        .filter(|p| p.x > rx())
        .collect();
    v.sort_by(|a, b| a.y.total_cmp(&b.y));
    v
}

#[test]
fn dragging_a_texture_set_eye_applies_the_same_visibility_to_rows_it_passes() {
    let mut h = app(1600.0, 1400.0, 128);
    {
        let s = h.app_mut();
        s.apply(Action::Project(NpAction::AddSet));
        s.apply(Action::Project(NpAction::AddSet));
        s.apply(Action::Project(NpAction::AddSet));
    }
    h.run();
    assert_eq!(h.sets().len(), 4);
    let uids: Vec<u32> = (0..4).map(|i| h.sets().get(i).unwrap().uid).collect();
    h.act(Action::ToggleSetVisible(uids[2]));
    h.run();

    let points = set_eyes(&h);
    assert_eq!(points.len(), 4);
    drag(&mut h, &points);
    for i in 0..4 {
        assert!(
            !h.sets().get(i).unwrap().visible,
            "セット {i} が隠れていない"
        );
    }

    h.act(Action::ToggleSetVisible(uids[1]));
    h.act(Action::ToggleSetVisible(uids[3]));
    h.run();
    let points = set_eyes(&h);
    assert_eq!(points.len(), 4);
    drag(&mut h, &points);
    for i in 0..4 {
        assert!(
            h.sets().get(i).unwrap().visible,
            "セット {i} が見えていない"
        );
    }
}

#[test]
fn clicking_a_texture_set_eye_toggles_only_that_set() {
    let mut h = app(1600.0, 1400.0, 128);
    {
        let s = h.app_mut();
        s.apply(Action::Project(NpAction::AddSet));
        s.apply(Action::Project(NpAction::AddSet));
    }
    h.run();
    let points = set_eyes(&h);
    assert_eq!(points.len(), 3);
    click(&mut h, points[0]);
    h.run();
    assert!(
        !h.sets().get(0).unwrap().visible,
        "押したセットが隠れていない"
    );
    for i in 1..3 {
        assert!(h.sets().get(i).unwrap().visible, "セット {i} まで隠れた");
    }
}

#[test]
fn dragging_a_layer_eye_applies_the_same_visibility_to_rows_it_passes() {
    let mut h = app(1600.0, 1400.0, 128);
    {
        let s = h.app_mut();
        s.apply(Action::NewLayer);
        s.apply(Action::NewLayer);
        s.apply(Action::NewLayer);
    }
    h.run();
    // 下から上の並び。上から 3 番目は元から隠しておく。
    let ids: Vec<_> = h.doc().layers().iter().map(|l| l.id()).collect();
    assert_eq!(ids.len(), 4);
    h.act(Action::ToggleVisible(ids[1]));
    h.run();

    let points = eyes(&h);
    assert_eq!(points.len(), 4);
    let undo_before = h.doc().undo_count();
    // 一番上（表示）を押して隠し、そのまま下までなぞる。三番目は元から隠れているので、開かず隠れたまま。
    drag(&mut h, &points);
    assert_eq!(
        h.doc().layers().iter().map(|l| l.id()).collect::<Vec<_>>(),
        ids,
        "なぞるドラッグでレイヤーの並びが変わった"
    );
    for layer in h.doc().layers() {
        assert!(!layer.visible(), "{:?} が隠れていない", layer.id());
    }
    // 1 回のドラッグは 1 回の Undo。取り消すと、なぞる前の表示（三番目だけ隠れている）へ一度に戻る。
    assert_eq!(
        h.doc().undo_count(),
        undo_before + 1,
        "なぞるドラッグが 1 回の Undo になっていない"
    );
    h.act(Action::Undo);
    h.run();
    for layer in h.doc().layers() {
        assert_eq!(
            layer.visible(),
            layer.id() != ids[1],
            "{:?} がなぞる前の表示へ戻っていない",
            layer.id()
        );
    }
    h.act(Action::Redo);
    h.run();

    // 一番上と三番目は隠れ、二番目と一番下は見えている状態にして、一番上（隠れている）を押して見せ、そのまま下までなぞる。
    // 元から隠れていた行も、押した行の元の表示（隠れている）の反対に揃う。
    {
        let s = h.app_mut();
        s.apply(Action::ToggleVisible(ids[2]));
        s.apply(Action::ToggleVisible(ids[0]));
    }
    h.run();
    let points = eyes(&h);
    assert_eq!(points.len(), 4);
    drag(&mut h, &points);
    assert_eq!(
        h.doc().layers().iter().map(|l| l.id()).collect::<Vec<_>>(),
        ids,
        "なぞるドラッグでレイヤーの並びが変わった"
    );
    for layer in h.doc().layers() {
        assert!(layer.visible(), "{:?} が見えていない", layer.id());
    }
}

#[test]
fn clicking_a_layer_eye_toggles_only_that_layer() {
    let mut h = app(1600.0, 1400.0, 128);
    {
        let s = h.app_mut();
        s.apply(Action::NewLayer);
        s.apply(Action::NewLayer);
    }
    h.run();
    let ids: Vec<_> = h.doc().layers().iter().map(|l| l.id()).collect();
    let points = eyes(&h);
    assert_eq!(points.len(), 3);
    click(&mut h, points[0]);
    h.run();
    let now: Vec<_> = h
        .doc()
        .layers()
        .iter()
        .map(|l| (l.id(), l.visible()))
        .collect();
    assert_eq!(now[2].0, ids[2]);
    assert!(!now[2].1, "押したレイヤーが隠れていない");
    for (id, visible) in &now[..2] {
        assert!(*visible, "{id:?} まで隠れた");
    }
}
