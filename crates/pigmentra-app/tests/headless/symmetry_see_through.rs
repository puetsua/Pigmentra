//! 3D 対称定規の「見えない面にも写す」（`Ruler::see_through`）の入口と動作の確認（issue #13）。
use pigmentra_app::{
    commands,
    lang::Lang,
    rulers::{ops::configure_new, RulerAction, RulerState},
    shell,
    state::{Action, AppState},
    ui::menu::Entry,
};
use pigmentra_core::{
    glam::{DVec2, DVec3},
    Ruler, RulerId, RulerKind,
};

#[test]
fn see_through_default_applies_only_to_3d_symmetry_rulers() {
    let state = RulerState {
        kind: RulerKind::Symmetry,
        see_through: true,
        ..RulerState::default()
    };

    let model = configure_new(
        &state,
        Ruler::model(
            RulerId(1),
            RulerKind::Symmetry,
            DVec3::ZERO,
            DVec3::X,
            DVec3::Y,
        ),
    );
    assert!(model.see_through);
    assert!(model.validate().is_ok());

    let canvas = configure_new(
        &state,
        Ruler::canvas(RulerId(2), RulerKind::Symmetry, DVec2::ZERO, DVec2::X),
    );
    assert!(!canvas.see_through);
    assert!(canvas.validate().is_ok());
}

#[test]
fn see_through_command_is_under_ruler_namespace_and_not_in_view_menu() {
    assert!(commands::COMMANDS
        .iter()
        .any(|c| c.id == "ruler.symmetry_hidden_surfaces"));
    assert!(!commands::COMMANDS
        .iter()
        .any(|c| c.id == "view.symmetry_hidden_surfaces"));
    for lang in [Lang::En, Lang::Ja, Lang::ZhTw] {
        for key in [
            "commands-paint-hidden-surfaces",
            "rulers-paint-hidden-surfaces-3d",
            "rulers-paint-hidden-surfaces-tip",
        ] {
            let text = lang.t(key);
            assert!(!text.is_empty() && text != key, "missing {key} in {lang:?}");
        }
    }
    let app = AppState::new_in(64, 64, Lang::En);
    assert!(
        !shell::menu_entries(&app, 5).into_iter().any(|entry| {
            matches!(
                entry,
                Entry::Item {
                    action: Action::Ruler(RulerAction::ToggleSeeThrough),
                    ..
                }
            )
        }),
        "ToggleSeeThrough should not be in the View menu"
    );
}

#[test]
fn toggle_see_through_action_tracks_active_3d_symmetry_ruler_with_undo() {
    let mut app = AppState::new_in(64, 64, Lang::En);

    // 3D 対称定規が無いとき: 操作しても文書は変わらない
    assert!(app.active_3d_symmetry_ruler().is_none());
    let rev_before = app.session.doc.revision();
    app.apply(Action::Ruler(RulerAction::ToggleSeeThrough));
    assert_eq!(app.session.doc.revision(), rev_before);

    // 既定値 true で 3D 対称定規を作成すると、有効な状態で保持される
    app.rulers.kind = RulerKind::Symmetry;
    app.rulers.see_through = true;
    let ruler = configure_new(
        &app.rulers,
        Ruler::model(
            RulerId(1),
            RulerKind::Symmetry,
            DVec3::ZERO,
            DVec3::X,
            DVec3::Y,
        ),
    );
    app.apply(Action::Ruler(RulerAction::Create(ruler)));
    assert_eq!(
        app.active_3d_symmetry_ruler().map(|(_, r)| r.see_through),
        Some(true)
    );

    // 切り替えると false になり、Undo で true に戻る
    app.apply(Action::Ruler(RulerAction::ToggleSeeThrough));
    assert_eq!(
        app.active_3d_symmetry_ruler().map(|(_, r)| r.see_through),
        Some(false)
    );

    app.apply(Action::Undo);
    assert_eq!(
        app.active_3d_symmetry_ruler().map(|(_, r)| r.see_through),
        Some(true)
    );
}
