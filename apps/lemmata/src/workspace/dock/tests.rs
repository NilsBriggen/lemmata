use super::*;
use crate::theme;
use crate::workspace::panels::side_head;
use egui_kittest::kittest::Queryable;

fn panes() -> Rect {
    Rect::from_min_size(egui::pos2(52.0, 48.0), vec2(1228.0, 752.0))
}

#[test]
fn a_dock_round_trips_and_an_unknown_word_means_left() {
    for d in [Dock::Left, Dock::Right, Dock::Float] {
        assert_eq!(Dock::from_str(d.as_str()), d);
    }
    assert_eq!(Dock::from_str(""), Dock::Left);
    assert_eq!(Dock::from_str("bottom"), Dock::Left);
    assert_eq!(Dock::default(), Dock::Left);
    assert_eq!(Settings::default().side_dock, "left");
}

#[test]
fn the_dock_survives_a_settings_round_trip() {
    let s = Settings {
        side_dock: Dock::Right.as_str().into(),
        ..Settings::default()
    };
    let json = serde_json::to_string(&s).unwrap();
    assert!(json.contains("\"sideDock\":\"right\""), "{json}");
    let back: Settings = serde_json::from_str(&json).unwrap();
    assert_eq!(Dock::from_str(&back.side_dock), Dock::Right);
    // A settings file from before docking has no such key.
    let mut old: serde_json::Value = serde_json::from_str(&json).unwrap();
    old.as_object_mut().unwrap().remove("sideDock");
    let old: Settings = serde_json::from_value(old).unwrap();
    assert_eq!(Dock::from_str(&old.side_dock), Dock::Left);
}

#[test]
fn widths_keep_their_old_limits_on_a_roomy_window() {
    assert_eq!(width_bounds(false, 1228.0, 1280.0).0, 180.0);
    assert_eq!(width_bounds(true, 1228.0, 1920.0).0, 240.0);
    // Never wider than 480, 45% of the panes, or what leaves the editor 360 px.
    assert_eq!(width_bounds(true, 1228.0, 1920.0).1, 480.0);
    assert_eq!(width_bounds(true, 900.0, 1280.0).1, 405.0);
    // A pane too narrow for both gives the minimum, never less.
    assert_eq!(width_bounds(true, 600.0, 1280.0).1, 240.0);
}

#[test]
fn small_windows_give_the_minimum_back_but_not_below_the_floor() {
    let (min_roomy, _) = width_bounds(true, 1228.0, 1280.0);
    let (min_small, _) = width_bounds(true, 1048.0, 1100.0);
    assert!(min_small < min_roomy, "{min_small} vs {min_roomy}");
    assert!(min_small >= MIN_FLOOR_W);
    // A compact panel is already narrow: it keeps its 180.
    assert_eq!(width_bounds(false, 1048.0, 1100.0).0, 180.0);
    // Even a tiny pane never drives the minimum under the floor.
    assert_eq!(width_bounds(true, 100.0, 300.0).0, MIN_FLOOR_W);
}

#[test]
fn the_bounds_never_cross_whatever_the_window() {
    for viewport in [320.0, 700.0, 1000.0, 1100.0, 1279.0, 1280.0, 1920.0, 3840.0] {
        for panes_w in [0.0, 150.0, 300.0, 700.0, 1048.0, 1228.0, 3000.0] {
            for wide in [false, true] {
                let (lo, hi) = width_bounds(wide, panes_w, viewport);
                assert!(lo <= hi, "{lo} > {hi} ({wide}, {panes_w}, {viewport})");
                assert!(lo >= MIN_FLOOR_W && hi <= MAX_W);
            }
        }
    }
}

#[test]
fn a_left_dock_takes_the_left_and_pushes_the_cards_right() {
    let l = layout(Dock::Left, panes(), 312.0, true, false, false);
    assert_eq!(l.side, Rect::from_min_size(panes().min, vec2(312.0, 752.0)));
    assert_eq!(l.cards.left(), panes().left() + 312.0 + CARD_PAD);
    assert_eq!(l.cards.right(), panes().right() - CARD_PAD);
    assert_eq!(l.edge_x, l.side.right() + CARD_PAD / 2.0);
    assert!(!l.overlay && !l.grows_left);
    // Side panel, gap, cards: nothing overlaps.
    assert!(l.side.right() + CARD_PAD <= l.cards.left());
}

#[test]
fn a_right_dock_takes_the_right_and_the_handle_grows_leftwards() {
    let l = layout(Dock::Right, panes(), 312.0, true, false, false);
    assert_eq!(l.side.right(), panes().right());
    assert_eq!(l.side.width(), 312.0);
    assert_eq!(l.cards.left(), panes().left());
    assert_eq!(l.cards.right(), l.side.left() - CARD_PAD);
    assert_eq!(l.edge_x, l.side.left() - CARD_PAD / 2.0);
    assert!(l.grows_left && !l.overlay);
}

#[test]
fn an_undocked_panel_floats_and_the_cards_keep_all_their_room() {
    let closed = layout(Dock::Left, panes(), 0.0, false, false, false);
    let l = layout(Dock::Float, panes(), 312.0, true, false, false);
    assert!(l.overlay);
    assert_eq!(l.cards, closed.cards);
    assert_eq!(l.side, Rect::from_min_size(panes().min, vec2(312.0, 752.0)));
    assert_eq!(l.edge_x, l.side.right());
}

#[test]
fn a_narrow_window_makes_a_drawer_of_any_dock() {
    for dock in [Dock::Left, Dock::Right, Dock::Float] {
        let narrow = Rect::from_min_size(egui::pos2(52.0, 48.0), vec2(500.0, 600.0));
        let l = layout(dock, narrow, 400.0, true, true, false);
        assert!(l.overlay, "{dock:?}");
        // As wide as asked, but the strip of editor to dismiss it stays.
        assert_eq!(l.side.min, narrow.min);
        assert_eq!(l.side.width(), 400.0_f32.min(narrow.width() - 44.0));
        assert_eq!(l.cards.left(), narrow.left());
    }
}

#[test]
fn a_closed_panel_or_focus_mode_leaves_no_trace() {
    for dock in [Dock::Left, Dock::Right, Dock::Float] {
        let closed = layout(dock, panes(), 312.0, false, false, false);
        assert_eq!(closed.side.width(), 0.0);
        assert!(!closed.overlay);
        assert_eq!(closed.cards.left(), panes().left());
        assert_eq!(closed.cards.right(), panes().right() - CARD_PAD);
    }
    let focus = layout(Dock::Right, panes(), 0.0, false, false, true);
    assert_eq!(focus.cards.left(), panes().left() + CARD_PAD);
}

#[test]
fn a_dock_request_changes_only_what_it_names() {
    let mut s = Settings::default();
    assert!(Request::Dock(Dock::Right).apply(&mut s, SidePanel::Files));
    assert_eq!(s.side_dock, "right");
    // Asking for what is already there is no change to save.
    assert!(!Request::Dock(Dock::Right).apply(&mut s, SidePanel::Files));
    assert!(Request::Dock(Dock::Float).apply(&mut s, SidePanel::Git));
    assert_eq!(s.side_dock, "float");
}

#[test]
fn each_kind_of_panel_remembers_its_own_width_and_resets_alone() {
    let mut s = Settings::default();
    let defaults = Settings::default();
    set_width(&mut s, SidePanel::Files, 300.0);
    set_width(&mut s, SidePanel::Git, 400.0);
    set_width(&mut s, SidePanel::Ai, 440.0);
    // Files and Outline share the compact width, the tools share theirs, the AI keeps its own.
    assert_eq!(width_of(&mut s, SidePanel::Outline), 300.0);
    assert_eq!(width_of(&mut s, SidePanel::Comments), 400.0);
    assert_eq!(width_of(&mut s, SidePanel::Todos), 400.0);
    assert_eq!(width_of(&mut s, SidePanel::Ai), 440.0);

    assert!(Request::ResetWidth.apply(&mut s, SidePanel::Git));
    assert_eq!(s.tool_sidebar_width, defaults.tool_sidebar_width);
    assert_eq!(s.sidebar_width, 300.0, "Files keeps its width");
    assert_eq!(s.ai.sidebar_width, 440.0, "the AI panel keeps its width");
    // Already at the default: nothing to save.
    assert!(!Request::ResetWidth.apply(&mut s, SidePanel::Git));
}

/// Drives `resize_handle` the way the frame does, on a left-docked 312 px panel.
fn handle_harness(dock: Dock, panel: SidePanel) -> egui_kittest::Harness<'static, Settings> {
    crate::testing::cpu_harness_state(
        [900.0, 400.0],
        theme::LIGHT,
        move |ui, s: &mut Settings| {
            let panes = Rect::from_min_size(egui::pos2(0.0, 0.0), vec2(900.0, 400.0));
            let (lo, hi) = width_bounds(panel.is_wide(), panes.width(), 1400.0);
            let w = width_of(s, panel).clamp(lo, hi);
            let lay = layout(dock, panes, w, true, false, false);
            resize_handle(ui, &theme::LIGHT, s, panel, &lay, panes.y_range(), (lo, hi));
        },
        Settings::default(),
    )
}

#[test]
fn the_arrow_keys_resize_a_left_panel_and_stay_inside_the_bounds() {
    let mut h = handle_harness(Dock::Left, SidePanel::Git);
    h.run();
    h.get_by_label("Resize the side panel").focus();
    h.run();
    h.key_press(egui::Key::ArrowRight);
    h.run();
    assert_eq!(h.state().tool_sidebar_width, 328.0);
    h.key_press(egui::Key::ArrowLeft);
    h.key_press(egui::Key::ArrowLeft);
    h.run();
    assert_eq!(h.state().tool_sidebar_width, 296.0);
    // Held down, it stops at the minimum (240 on a roomy window).
    for _ in 0..12 {
        h.key_press(egui::Key::ArrowLeft);
        h.run();
    }
    assert_eq!(h.state().tool_sidebar_width, 240.0);
    // Other kinds of panel are untouched.
    assert_eq!(h.state().sidebar_width, Settings::default().sidebar_width);
}

#[test]
fn the_right_docked_handle_grows_the_panel_when_pulled_left() {
    let mut h = handle_harness(Dock::Right, SidePanel::Files);
    h.run();
    h.get_by_label("Resize the side panel").focus();
    h.run();
    h.key_press(egui::Key::ArrowLeft);
    h.run();
    assert_eq!(h.state().sidebar_width, 248.0);
    h.key_press(egui::Key::ArrowRight);
    h.key_press(egui::Key::ArrowRight);
    h.run();
    assert_eq!(h.state().sidebar_width, 216.0);
}

#[test]
fn dragging_the_handle_resizes_and_a_double_click_resets() {
    let mut h = handle_harness(Dock::Left, SidePanel::Git);
    h.run();
    // The handle sits at x = 312 + 4.
    let grab = egui::pos2(316.0, 200.0);
    h.hover_at(grab);
    h.run();
    let mut t = h.ctx.input(|i| i.time);
    let mut press = |h: &mut egui_kittest::Harness<Settings>, pos, pressed| {
        t += 0.03;
        h.input_mut().time = Some(t);
        h.event(egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    };
    press(&mut h, grab, true);
    for x in [330.0, 350.0, 380.0] {
        h.event(egui::Event::PointerMoved(egui::pos2(x, 200.0)));
        h.step();
    }
    press(&mut h, egui::pos2(380.0, 200.0), false);
    h.run();
    assert!(
        h.state().tool_sidebar_width > 340.0,
        "{}",
        h.state().tool_sidebar_width
    );
    // Two quick clicks on the (moved) handle reset it.
    let handle = egui::pos2(h.state().tool_sidebar_width as f32 + 4.0, 200.0);
    h.hover_at(handle);
    h.run();
    for _ in 0..2 {
        press(&mut h, handle, true);
        press(&mut h, handle, false);
    }
    h.run();
    assert_eq!(
        h.state().tool_sidebar_width,
        Settings::default().tool_sidebar_width
    );
}

/// A panel header with the dock button, as the frame draws it.
fn header_harness(dock: Dock, published: bool) -> egui_kittest::Harness<'static, Vec<Request>> {
    crate::testing::cpu_harness_state(
        [320.0, 200.0],
        theme::LIGHT,
        move |ui, seen: &mut Vec<Request>| {
            publish(ui.ctx(), published.then_some(HeaderState { dock }));
            side_head(ui, &theme::LIGHT, "Files", |_| {});
            seen.extend(take_request(ui.ctx()));
        },
        Vec::new(),
    )
}

#[test]
fn every_panel_header_offers_the_dock_menu_and_reports_the_choice() {
    let mut h = header_harness(Dock::Left, true);
    h.run();
    h.get_by_label("Panel position").click();
    h.run();
    h.get_by_label("Dock on the right").click();
    h.run();
    assert_eq!(h.state().as_slice(), [Request::Dock(Dock::Right)]);

    // The menu closes after a choice, and offers a way back and a width reset.
    assert!(h.query_by_label("Dock on the left").is_none());
    h.get_by_label("Panel position").click();
    h.run();
    h.get_by_label("Undock (float over the editor)").click();
    h.run();
    h.get_by_label("Panel position").click();
    h.run();
    h.get_by_label("Reset width").click();
    h.run();
    assert_eq!(
        h.state().as_slice(),
        [
            Request::Dock(Dock::Right),
            Request::Dock(Dock::Float),
            Request::ResetWidth
        ]
    );
}

#[test]
fn the_header_has_no_dock_button_in_a_drawer_or_on_its_own() {
    let mut h = header_harness(Dock::Left, false);
    h.run();
    assert!(h.query_by_label("Panel position").is_none());
    // The title is still there.
    assert!(h.query_by_label("Files").is_some() || h.query_by_label("FILES").is_some());
}
