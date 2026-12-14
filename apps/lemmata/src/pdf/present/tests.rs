use super::*;
use egui_kittest::kittest::Queryable;

#[test]
fn stroke_points_are_simplified_and_capped() {
    let dense: Vec<[f32; 2]> = (0..5000).map(|i| [i as f32 * 1e-5, 0.5]).collect();
    let out = simplify_stroke_points(&dense);
    assert!(out.len() <= 1024, "{} points kept", out.len());
    assert!(out.len() < dense.len());
    assert_eq!(*out.last().unwrap(), *dense.last().unwrap());
    assert_eq!(
        simplify_stroke_points(&[[0.1, 0.1], [0.2, 0.2]]),
        vec![[0.1, 0.1], [0.2, 0.2]]
    );
}

#[test]
fn invalidating_renders_bumps_epoch_and_drops_pending() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    p.asked.insert((0, scale_key(1.0)));
    let before = p.engine.epoch.load(Ordering::Relaxed);
    p.invalidate_renders();
    assert!(p.engine.epoch.load(Ordering::Relaxed) > before);
    assert!(p.asked.is_empty());
}

#[test]
fn receive_caps_texture_uploads_per_frame() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    // Overview keeps every page, so only the per-frame cap limits arrivals here.
    p.overview = true;
    let tx = p.engine.done_sender();
    for page in 0..5 {
        tx.send(Done::Rendered {
            doc: p.doc,
            page,
            scale: 1.0,
            dark: false,
            thumb: false,
            image: egui::ColorImage::filled([32, 32], Color32::WHITE),
        })
        .unwrap();
    }
    p.receive(&ctx);
    assert_eq!(p.tex.len(), 2, "a burst is spread over frames");
    receive_all(&mut p, &ctx);
    assert_eq!(p.tex.len(), 5);
}

#[test]
fn highlighter_cache_evicts_by_bytes() {
    let ctx = egui::Context::default();
    let mut cache = HighlighterCache::default();
    let side = 512;
    let bytes = side * side * 4;
    let n = MAX_HIGHLIGHTER_BYTES / bytes + 4;
    for i in 0..n {
        let tex = ctx.load_texture(
            format!("hl-{i}"),
            egui::ColorImage::filled([side, side], Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        cache.insert_committed(
            (i as u64, side as u32, side as u32),
            CachedHighlightMask {
                tex,
                uv_rect: Rect::NOTHING,
                last_used: i as u64,
                bytes,
            },
        );
        cache.trim();
    }
    assert!(cache.committed_bytes <= MAX_HIGHLIGHTER_BYTES);
    assert!(cache.committed.len() < n);
}

fn test_presentation(ctx: &egui::Context) -> Presentation {
    let mut p = Presentation::new(ctx, Arc::new(Vec::new()), 1);
    p.sizes = vec![
        vec2(362.83, 272.13),
        vec2(362.83, 272.13),
        vec2(362.83, 272.13),
    ];
    p
}

/// Drains queued engine messages through the per-frame upload cap in `receive`.
fn receive_all(p: &mut Presentation, ctx: &egui::Context) {
    for _ in 0..16 {
        p.receive(ctx);
    }
}

fn setup_fonts(ctx: &egui::Context) {
    crate::theme::install_fonts(ctx);
    crate::theme::apply(ctx, &crate::theme::DARK);
}

#[test]
fn audience_hud_stays_stable_and_clickable_on_hover() {
    let mut h = egui_kittest::Harness::builder()
        .with_size([1200.0, 740.0])
        .with_context_setup(setup_fonts)
        .build_ui_state(
            |ui, state: &mut (Option<Presentation>, bool)| {
                let p = state.0.get_or_insert_with(|| test_presentation(ui.ctx()));
                stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
            },
            (None, true),
        );
    h.step();

    // Move pointer into the bottom HUD bar region.
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pos2(600.0, 740.0 - 32.0)));
    h.step();

    let presenter_rect = h
        .query_by_label("Presenter")
        .expect("HUD should appear when pointer enters bottom bar")
        .rect();
    // Move pointer directly onto the Presenter button and hold steady PAST the 2.2s idle
    // auto-hide window (via simulated time), verifying zero oscillation and no premature hide.
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(presenter_rect.center()));
    for frame in 0..12 {
        crate::testing::advance_time_and_step(&mut h, 0.3);
        assert!(
            h.query_by_label("Presenter").is_some(),
            "audience bottom HUD flickered or hid while hovered on frame {frame}"
        );
    }
    crate::testing::assert_settles(&mut h, "audience HUD hovered");
    crate::testing::assert_ui_geometry(&h, "audience HUD hovered");

    // Clicking a non-button gap inside the HUD pill must be blocked and NOT advance the slide.
    let hud_gap = pos2(presenter_rect.left() - 4.0, presenter_rect.center().y);
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(hud_gap));
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: hud_gap,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: hud_gap,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    assert_eq!(
        h.state().0.as_ref().unwrap().page,
        1,
        "clicking HUD pill padding should not advance slide"
    );

    // Clicking Presenter activates presenter mode without advancing the slide.
    h.get_by_label("Presenter").click();
    h.step();
    {
        let p = h.state().0.as_ref().unwrap();
        assert!(
            p.presenter,
            "clicking Presenter should enable presenter mode"
        );
        assert_eq!(
            p.page, 1,
            "clicking Presenter should not fall through to advance slide"
        );
    }

    // Clicking Next slide advances from slide 1 to slide 2.
    h.get_by_label("Next slide").click();
    h.step();
    assert_eq!(h.state().0.as_ref().unwrap().page, 2);

    // Clicking Annotate toggles Pen on AND keeps the HUD usable while hovered so Pen can be
    // toggled back off cleanly.
    h.get_by_label("Annotate slide (D)").click();
    h.step();
    assert_eq!(h.state().0.as_ref().unwrap().tool, StageTool::Pen);
    assert!(
        h.query_by_label("Annotate slide (D)").is_some(),
        "HUD should remain interactive while hovered even with Pen active"
    );
    // While Pen is active + slide frozen, clicking the stage must NOT advance slides behind
    // the frozen audience screen (PRES-14).
    h.state_mut().0.as_mut().unwrap().frozen_page = Some(DeckItem::Pdf(1));
    let stage_pt = pos2(900.0, 300.0);
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(stage_pt));
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: stage_pt,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: stage_pt,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    assert_eq!(
        h.state().0.as_ref().unwrap().page,
        2,
        "stage click with frozen+Pen should not advance slide"
    );

    // Move back to HUD and toggle Pen off.
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(presenter_rect.center()));
    h.step();
    h.get_by_label("Annotate slide (D)").click();
    h.step();
    assert_eq!(h.state().0.as_ref().unwrap().tool, StageTool::None);
}

#[test]
fn presenter_footer_popovers_isolation_and_viewport_matrix() {
    // Contract: per-page texture cache holds at least 4 sizes (audience + presenter + Beamer
    // notes + filmstrip) so Presenter View never enters an eviction/re-render loop (PRES-02).
    const { assert!(MAX_RENDERED_SIZES_PER_PAGE >= 4) };

    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut (Option<Presentation>, bool)| {
            let p = state.0.get_or_insert_with(|| test_presentation(ui.ctx()));
            state.1 = p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        (None, true),
    );
    h.step();

    // Speaker notes auto-hide when the deck has no notes; View popover toggles them on/off
    // and updates panel visibility cleanly.
    assert!(
        !h.state().0.as_ref().unwrap().notes_visible(),
        "notes panel should auto-hide on decks with no speaker notes"
    );
    h.get_by_label("View").click();
    h.run_steps(2);
    assert!(h.state().0.as_ref().unwrap().view_menu_open);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Speaker notes")
        .click();
    h.run_steps(2);
    assert!(
        h.state().0.as_ref().unwrap().notes_visible(),
        "View switch should show Speaker notes panel"
    );
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Next slide")
        .click();
    h.run_steps(2);
    assert!(
        !h.state().0.as_ref().unwrap().store.show_next,
        "View switch should hide Next slide panel"
    );
    // Dismiss View popover by clicking outside.
    h.state_mut().0.as_mut().unwrap().view_menu_open = false;
    h.state_mut().0.as_mut().unwrap().store.show_next = true;
    h.run_steps(2);

    // Open Save PDF popover, verify clicking directly over the underlying Overview button
    // dismisses the popover via the foreground scrim WITHOUT toggling Overview (PRES-08).
    let overview_pos = h.get_by_label("Overview").rect().center();
    h.get_by_label("Save PDF").click();
    h.run_steps(2);
    assert!(h.state().0.as_ref().unwrap().export_menu_open);
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(overview_pos));
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: overview_pos,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    });
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: overview_pos,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::NONE,
    });
    h.run_steps(2);
    {
        let p = h.state().0.as_ref().unwrap();
        assert!(!p.export_menu_open, "outside click should close popover");
        assert!(
            !p.overview,
            "outside click on popover scrim must not leak release to Overview"
        );
    }

    // Open Save PDF popover again and trigger annotated handout export.
    h.get_by_label("Save PDF").click();
    h.run_steps(2);
    h.get_by_label("Slides + speaker notes (handout)…").click();
    h.run_steps(2);
    let p = h.state_mut().0.as_mut().unwrap();
    assert!(!p.export_menu_open);
    let actions = p.take_actions();
    assert!(matches!(
        actions.as_slice(),
        [PresentAction::ExportPdf {
            include_notes: true
        }]
    ));

    // Keys behind overlays/popovers must not mutate slides/blanking (PRES-05),
    // overview/go clears editing_notes (PRES-07), and close_presenter_console resets flags (PRES-06).
    p.editing_notes = true;
    p.go(2.0);
    assert!(!p.editing_notes, "go() should clear editing_notes");
    p.shortcuts_open = true;
    h.key_press(egui::Key::ArrowRight);
    let ctx = h.ctx.clone();
    let keep = h.state_mut().0.as_mut().unwrap().keys(&ctx, true);
    assert!(keep);
    assert_eq!(
        h.state().0.as_ref().unwrap().page,
        2,
        "ArrowRight behind shortcuts_open must not advance slide"
    );
    h.state_mut().0.as_mut().unwrap().close_presenter_console();
    {
        let p = h.state().0.as_ref().unwrap();
        assert!(
            !p.presenter
                && !p.shortcuts_open
                && !p.editing_notes
                && !p.target_menu_open
                && !p.view_menu_open
        );
    }

    // Sweep every viewport size from 1400x900 down to 35x35 across overlays, modes, and BOTH
    // light and dark themes (catches PRES-03, PRES-04, PRES-09, PRES-10, PRES-17, PRES-18).
    for (theme_name, pal) in [("light", crate::theme::LIGHT), ("dark", crate::theme::DARK)] {
        for &size in crate::testing::VIEWPORT_MATRIX {
            for mode in 0..8u8 {
                let mut mh = crate::testing::cpu_harness_state(
                    size,
                    pal,
                    move |ui, state: &mut Option<Presentation>| {
                        let p = state.get_or_insert_with(|| {
                            let mut pr = test_presentation(ui.ctx());
                            pr.store.target_minutes = Some(15);
                            pr.store.show_notes = Some(mode != 5);
                            pr.store.notes_on_right = mode == 6;
                            pr.store.force_dark = mode == 6;
                            pr.store.filmstrip = mode == 1;
                            pr.target_menu_open = mode == 2;
                            pr.export_menu_open = mode == 3;
                            pr.shortcuts_open = mode == 4;
                            pr.view_menu_open = mode == 5;
                            pr.overview = mode == 7;
                            if mode == 1 {
                                pr.tool = StageTool::Pen;
                                pr.store.annotations.insert(
                                    1,
                                    vec![StrokePath {
                                        color: PenColor::Crimson,
                                        width: StrokeSize::Medium.pen_width(),
                                        highlighter: false,
                                        points: vec![[0.2, 0.2], [0.4, 0.3]],
                                    }],
                                );
                            }
                            if mode == 6 {
                                pr.frozen_page = Some(DeckItem::Pdf(1));
                                pr.tool = StageTool::Laser;
                                pr.tex_notes.insert(1, "# Intro\n- Key point".into());
                                pr.tex_notes.insert(2, "Transition to results".into());
                            }
                            pr
                        });
                        p.presenter_ui(ui, &pal);
                    },
                    None,
                );
                mh.run_steps(2);
                crate::testing::assert_ui_geometry(
                    &mh,
                    &format!("presenter_ui theme={theme_name} size={size:?} mode={mode}"),
                );
            }
        }
    }
}

#[test]
fn presenter_customization_notes_swap_dark_stage_and_frozen_push() {
    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.tex_notes.insert(1, "# Opening\n- Welcome".into());
                pr.tex_notes
                    .insert(2, "Highlight the convergence proof".into());
                pr
            });
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);

    // Deck with .tex notes auto-shows Speaker notes and reports "From .tex" origin.
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.notes_visible());
        assert_eq!(p.note_origin(1), Some("From .tex"));
        assert!(!p.can_reset_note_to_tex(1));
    }

    // Open View popover and toggle Notes on right + Dark stage.
    h.get_by_label("View").click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Notes on right")
        .click();
    h.run_steps(2);
    h.get_by_role_and_label(egui::accesskit::Role::CheckBox, "Dark stage")
        .click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.store.notes_on_right);
        assert!(p.store.force_dark);
        assert!(p.effective_palette(&crate::theme::LIGHT).dark);
        assert_eq!(PenColor::ALL.len(), 4);
    }
    // Close View popover, freeze audience on slide 1, browse to slide 2, and push slide 2.
    h.state_mut().as_mut().unwrap().view_menu_open = false;
    h.state_mut().as_mut().unwrap().toggle_freeze();
    h.state_mut().as_mut().unwrap().go(2.0);
    h.run_steps(2);
    assert_eq!(
        h.state().as_ref().unwrap().frozen_page,
        Some(DeckItem::Pdf(0))
    );
    assert!(h.state().as_ref().unwrap().filmstrip_scroll_pending);
    h.get_by_label("Show this slide to the audience while staying frozen")
        .click();
    h.run_steps(2);
    assert_eq!(
        h.state().as_ref().unwrap().frozen_page,
        Some(DeckItem::Pdf(1))
    );

    // Overview + Enter closes overview cleanly onto the selected slide.
    let mut h_ov = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut (Option<Presentation>, bool)| {
            let p = state.0.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.overview = true;
                pr
            });
            state.1 = p.keys(ui.ctx(), true);
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        (None, true),
    );
    h_ov.step();
    h_ov.key_press(egui::Key::ArrowRight);
    h_ov.step();
    assert_eq!(h_ov.state().0.as_ref().unwrap().page, 2);
    assert!(h_ov.state().0.as_ref().unwrap().overview);
    h_ov.key_press(egui::Key::Enter);
    h_ov.step();
    assert!(h_ov.state().1);
    assert!(!h_ov.state().0.as_ref().unwrap().overview);
    assert_eq!(h_ov.state().0.as_ref().unwrap().page, 2);
}

#[test]
fn whiteboards_sections_highlighter_shift_lines_and_rehearsal_timings() {
    let mut h = crate::testing::cpu_harness_state(
        [1200.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.sections.insert(1, "Introduction".into());
                pr.sections.insert(3, "Appendix".into());
                pr
            });
            p.keys(ui.ctx(), true);
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);

    // Section quick-jump via Shift+ArrowRight / Shift+ArrowLeft and header popover.
    assert_eq!(h.state().as_ref().unwrap().page, 1);
    h.state_mut().as_mut().unwrap().jump_section(1);
    assert_eq!(h.state().as_ref().unwrap().page, 3);
    h.state_mut().as_mut().unwrap().jump_section(-1);
    assert_eq!(h.state().as_ref().unwrap().page, 1);
    h.run_steps(2);
    h.get_by_label("Introduction").click();
    h.run_steps(2);
    assert!(h.state().as_ref().unwrap().sections_menu_open);
    h.get_by_label("Appendix").click();
    h.run_steps(2);
    assert_eq!(h.state().as_ref().unwrap().page, 3);
    assert!(!h.state().as_ref().unwrap().sections_menu_open);

    // Insert a blank whiteboard slide after slide 3: switches to it and arms Pen automatically.
    h.get_by_label("Add blank whiteboard slide (K)").click();
    h.run_steps(2);
    let wb_id = {
        let p = h.state().as_ref().unwrap();
        assert_eq!(p.total(), 4);
        assert_eq!(p.page, 4);
        assert_eq!(p.tool, StageTool::Pen);
        p.current_whiteboard_id().expect("should be on whiteboard")
    };

    // Toggle Grid on whiteboard and switch to translucent Highlighter, drawing a Shift-snapped line.
    h.get_by_label("Grid").click();
    h.run_steps(2);
    assert!(
        h.state()
            .as_ref()
            .unwrap()
            .store
            .whiteboard(wb_id)
            .unwrap()
            .grid
    );

    // Pen and Highlighter keep independent 3-step stroke sizes (Fine / Medium / Bold).
    h.get_by_label("Fine stroke").click();
    h.run_steps(2);
    assert_eq!(
        h.state().as_ref().unwrap().store.pen_size,
        StrokeSize::Small
    );

    h.state_mut()
        .as_mut()
        .unwrap()
        .toggle_tool(StageTool::Highlighter);
    h.run_steps(2);
    assert_eq!(
        h.state().as_ref().unwrap().store.highlighter_size,
        StrokeSize::Medium,
        "Highlighter keeps its own independent size"
    );
    h.get_by_label("Bold stroke").click();
    h.run_steps(2);
    assert_eq!(
        h.state().as_ref().unwrap().store.highlighter_size,
        StrokeSize::Large
    );
    let p0 = pos2(420.0, 320.0);
    let p1 = pos2(660.0, 324.0);
    h.input_mut()
        .events
        .push(egui::Event::ModifiersChanged(egui::Modifiers::SHIFT));
    h.input_mut().events.push(egui::Event::PointerMoved(p0));
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: p0,
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::SHIFT,
    });
    h.step();
    h.input_mut().events.push(egui::Event::PointerMoved(p1));
    h.step();
    h.input_mut().events.push(egui::Event::PointerButton {
        pos: p1,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::SHIFT,
    });
    h.input_mut()
        .events
        .push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        let wb = p.store.whiteboard(wb_id).unwrap();
        assert_eq!(wb.strokes.len(), 1);
        assert!(wb.strokes[0].highlighter);
        assert_eq!(
            wb.strokes[0].points.len(),
            2,
            "Shift-drag should produce a crisp 2-point straight line"
        );
        assert!(
            (wb.strokes[0].points[0][1] - wb.strokes[0].points[1][1]).abs() < 1e-5,
            "nearly horizontal Shift-line should snap cleanly to exact horizontal: {:?}",
            wb.strokes[0].points
        );
        assert_eq!(p.store.annotated_slide_count(), 1);

        // Direct geometry check for H/V snap and unconstrained diagonals.
        let r = Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 450.0));
        let h_snap = snap_straight_line([0.2, 0.5], [0.7, 0.51], r);
        assert!((h_snap[1] - 0.5).abs() < 1e-6);
        let v_snap = snap_straight_line([0.5, 0.2], [0.505, 0.8], r);
        assert!((v_snap[0] - 0.5).abs() < 1e-6);
        let diag = snap_straight_line([0.2, 0.2], [0.6, 0.6], r);
        assert_eq!(diag, [0.6, 0.6]);
    }

    // Rehearsal per-slide timings track cumulative time and slowest_slides ranks them.
    {
        let p = h.state_mut().as_mut().unwrap();
        p.slide_timings.insert(DeckItem::Pdf(0), 14.0);
        p.slide_timings.insert(DeckItem::Pdf(2), 42.0);
        let top = p.slowest_slides(2);
        assert_eq!(top[0].0, 3);
        assert_eq!(top[1].0, 1);
        p.reset_timer();
        assert!(p.slide_timings.is_empty());
    }

    // Remove whiteboard cleanly restores deck size and clamps page.
    h.get_by_label("Remove whiteboard slide").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert_eq!(p.total(), 3);
        assert_eq!(p.page, 3);
        assert!(p.current_whiteboard_id().is_none());
    }
    crate::testing::assert_ui_geometry(&h, "presenter post-whiteboard removal");
}

#[test]
fn laser_and_spotlight_only_light_while_pressed() {
    for tool in [StageTool::Laser, StageTool::Spotlight, StageTool::Zoom] {
        let mut h = crate::testing::cpu_harness_state(
            [1200.0, 740.0],
            crate::theme::DARK,
            move |ui, state: &mut (Option<Presentation>, bool)| {
                let p = state.0.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.tool = tool;
                    pr
                });
                stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
            },
            (None, true),
        );
        h.run_steps(2);

        // Hovering the slide with Laser/Spotlight enabled must NOT light the pointer.
        let center = pos2(600.0, 370.0);
        h.input_mut().events.push(egui::Event::PointerMoved(center));
        h.run_steps(2);
        assert!(
            h.state().0.as_ref().unwrap().pointer_uv.is_none(),
            "{tool:?} should stay off on hover alone"
        );

        // Pressing & holding on the slide lights the pointer.
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
        assert!(
            h.state().0.as_ref().unwrap().pointer_uv.is_some(),
            "{tool:?} should light while primary button is held"
        );
        crate::testing::assert_ui_geometry(&h, &format!("{tool:?} active"));

        // Releasing immediately turns the pointer back off.
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.run_steps(2);
        assert!(
            h.state().0.as_ref().unwrap().pointer_uv.is_none(),
            "{tool:?} should turn off on release"
        );
    }
}

#[test]
fn highlighter_mask_has_uniform_alpha_without_cap_or_bend_overlap() {
    let slide_size = vec2(800.0, 600.0);
    // A gnarly highlighter path combining horizontal segments, sharp hairpin reversals, and a
    // self-crossing loop — the exact cases that caused dark half-circles and shards in epaint.
    let stroke = StrokePath {
        color: PenColor::Crimson,
        width: 0.032,
        highlighter: true,
        points: vec![
            [0.20, 0.20],
            [0.65, 0.20],
            [0.25, 0.22], // sharp ~177 deg hairpin reversal
            [0.60, 0.50],
            [0.45, 0.65],
            [0.35, 0.50],
            [0.55, 0.45], // crosses back over itself
        ],
    };
    let (uv_rect, img) =
        rasterize_highlighter_mask(&stroke, slide_size, 1.0).expect("mask should rasterize");
    assert!(img.width() > 20 && img.height() > 20);
    assert!(uv_rect.width() > 0.0 && uv_rect.height() > 0.0);

    let sample = |u: f32, v: f32| -> Color32 {
        let fx = ((u - uv_rect.left()) / uv_rect.width() * img.width() as f32)
            .clamp(0.0, (img.width() - 1) as f32) as usize;
        let fy = ((v - uv_rect.top()) / uv_rect.height() * img.height() as f32)
            .clamp(0.0, (img.height() - 1) as f32) as usize;
        img.pixels[fy * img.width() + fx]
    };

    // Every interior point (start cap, sharp hairpin bend, self-crossing, end cap) must have
    // exact uniform opaque white coverage (255) so single-pass GPU tinting yields uniform alpha.
    for &[u, v] in &[
        [0.20, 0.20], // start endpoint
        [0.42, 0.20], // straight interior
        [0.65, 0.20], // hairpin vertex
        [0.25, 0.22], // second hairpin vertex
        [0.55, 0.45], // end endpoint
    ] {
        assert_eq!(
            sample(u, v),
            Color32::WHITE,
            "interior mask sample at ({u}, {v}) should be solid white"
        );
    }
    // Outside the stroke must stay completely transparent.
    assert_eq!(img.pixels[0], Color32::TRANSPARENT);

    // Single-point click dot also rasterizes cleanly as an opaque disc.
    let dot = StrokePath {
        color: PenColor::Amber,
        width: 0.032,
        highlighter: true,
        points: vec![[0.50, 0.50]],
    };
    let (dot_uv, dot_img) =
        rasterize_highlighter_mask(&dot, slide_size, 1.0).expect("dot should rasterize");
    let cx = ((0.50 - dot_uv.left()) / dot_uv.width() * dot_img.width() as f32) as usize;
    let cy = ((0.50 - dot_uv.top()) / dot_uv.height() * dot_img.height() as f32) as usize;
    assert_eq!(dot_img.pixels[cy * dot_img.width() + cx], Color32::WHITE);
}

#[test]
fn active_highlighter_keeps_distinct_native_res_textures_across_stage_and_filmstrip() {
    let mut h = crate::testing::cpu_harness_state(
        [1280.0, 820.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.store.filmstrip = true;
                pr.tool = StageTool::Highlighter;
                pr.active_stroke = Some(StrokePath {
                    color: PenColor::Crimson,
                    width: 0.032,
                    highlighter: true,
                    points: vec![[0.25, 0.20], [0.35, 0.80]],
                });
                pr
            });
            // Render both Audience stage and Presenter stage + Filmstrip in the same frame!
            let mut keep = true;
            stage::audience_ui(p, ui.ctx(), &crate::theme::LIGHT, &mut keep);
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);

    {
        let p = h.state().as_ref().unwrap();
        // Audience stage, Presenter current-slide card, and Filmstrip thumbnail must each get
        // their own active texture handle (never overwriting the main stage with a tiny
        // filmstrip thumbnail texture).
        assert!(
            p.hl_cache.active.len() >= 2,
            "expected distinct active textures per slide size, got {}",
            p.hl_cache.active.len()
        );
        let ids: HashSet<egui::TextureId> =
            p.hl_cache.active.values().map(|s| s.tex.id()).collect();
        assert_eq!(ids.len(), p.hl_cache.active.len());
        let max_tex_h = p
            .hl_cache
            .active
            .values()
            .map(|s| s.tex.size()[1])
            .max()
            .unwrap();
        assert!(
            max_tex_h > 200,
            "main stage active highlighter texture must stay crisp full-res, got height {max_tex_h}"
        );
    }

    // Finishing the stroke promotes the exact same GPU textures into `committed` with zero snap.
    let active_ids: HashSet<egui::TextureId> = h
        .state()
        .as_ref()
        .unwrap()
        .hl_cache
        .active
        .values()
        .map(|s| s.tex.id())
        .collect();
    h.state_mut().as_mut().unwrap().finish_active_stroke();
    let committed_ids: HashSet<egui::TextureId> = h
        .state()
        .as_ref()
        .unwrap()
        .hl_cache
        .committed
        .values()
        .map(|s| s.tex.id())
        .collect();
    assert!(active_ids.is_subset(&committed_ids));
}

#[test]
fn receive_enforces_vram_budget_in_overview_and_filmstrip_while_keeping_active_slides() {
    assert_eq!(MAX_TEX_BYTES, 256 * 1024 * 1024);

    let img_64 = || egui::ColorImage::filled([64, 64], Color32::WHITE);
    let one_tex_bytes = 64 * 64 * 4;

    for (overview, filmstrip) in [(true, false), (false, true)] {
        let ctx = egui::Context::default();
        let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 1);
        assert_eq!(p.tex_budget, MAX_TEX_BYTES);

        p.sizes = vec![vec2(362.83, 272.13); 10];
        p.overview = overview;
        p.store.filmstrip = filmstrip;
        // Insert 3 whiteboards before PDF page 1 so logical deck indices differ from PDF indices.
        // Deck: [Wb1, Wb2, Wb3, Pdf0, Pdf1, Pdf2, Pdf3, Pdf4, Pdf5, Pdf6, Pdf7, Pdf8, Pdf9]
        for id in 1..=3 {
            p.store.whiteboards.push(WhiteboardSlide {
                id,
                after_pdf_page: 0,
                grid: false,
                strokes: Vec::new(),
            });
        }
        // Current slide = deck 6 (Pdf 2), next slide = deck 7 (Pdf 3), frozen = deck 10 (Pdf 6).
        p.page = 6;
        p.frozen_page = Some(DeckItem::Pdf(6));
        assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(2)));
        assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(3)));
        assert_eq!(p.deck_item(10), Some(DeckItem::Pdf(6)));

        // Cap total GPU texture cache to 5 textures (80 KiB).
        p.tex_budget = 5 * one_tex_bytes;
        let tx = p.engine.done_sender();
        for page in 0..10 {
            tx.send(Done::Rendered {
                doc: p.doc,
                page,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: img_64(),
            })
            .unwrap();
        }
        receive_all(&mut p, &ctx);

        assert!(
            p.tex_bytes() <= p.tex_budget,
            "mode (overview={overview}, filmstrip={filmstrip}): tex_bytes {} exceeded budget {}",
            p.tex_bytes(),
            p.tex_budget
        );
        assert_eq!(p.tex.len(), 5);
        // Active presentation slides (current=Pdf2, next=Pdf3, frozen=Pdf6) must never be evicted.
        assert!(p.tex.contains_key(&(2, scale_key(1.0))));
        assert!(p.tex.contains_key(&(3, scale_key(1.0))));
        assert!(p.tex.contains_key(&(6, scale_key(1.0))));
        // The 2 remaining budget slots must hold the most recently used non-exempt pages (8 and 9).
        assert!(p.tex.contains_key(&(8, scale_key(1.0))));
        assert!(p.tex.contains_key(&(9, scale_key(1.0))));
        // Older non-exempt pages must have been evicted.
        for evicted in [0, 1, 4, 5, 7] {
            assert!(
                !p.tex.contains_key(&(evicted, scale_key(1.0))),
                "expected LRU non-exempt page {evicted} to be evicted"
            );
        }

        // Refresh page 8's `used` timestamp so page 9 becomes the LRU non-exempt texture,
        // then receive page 0: page 9 must be evicted while page 8 and active slides stay.
        p.frame += 1;
        p.tex.get_mut(&(8, scale_key(1.0))).unwrap().1 = p.frame;
        tx.send(Done::Rendered {
            doc: p.doc,
            page: 0,
            scale: 1.0,
            dark: false,
            thumb: false,
            image: img_64(),
        })
        .unwrap();
        p.receive(&ctx);
        assert!(p.tex_bytes() <= p.tex_budget);
        assert!(p.tex.contains_key(&(0, scale_key(1.0))));
        assert!(p.tex.contains_key(&(8, scale_key(1.0))));
        assert!(
            !p.tex.contains_key(&(9, scale_key(1.0))),
            "older page 9 should be evicted before recently used page 8"
        );
        assert!(p.tex.contains_key(&(2, scale_key(1.0))));
        assert!(p.tex.contains_key(&(3, scale_key(1.0))));
        assert!(p.tex.contains_key(&(6, scale_key(1.0))));

        // Even if budget is smaller than the exempt slides alone, receive() must terminate
        // cleanly, evict all non-exempt slides, and preserve current/next/frozen slides.
        p.tex_budget = one_tex_bytes;
        tx.send(Done::Rendered {
            doc: p.doc,
            page: 5,
            scale: 1.0,
            dark: false,
            thumb: false,
            image: img_64(),
        })
        .unwrap();
        p.receive(&ctx);
        assert_eq!(p.tex.len(), 3);
        assert!(p.tex.contains_key(&(2, scale_key(1.0))));
        assert!(p.tex.contains_key(&(3, scale_key(1.0))));
        assert!(p.tex.contains_key(&(6, scale_key(1.0))));
    }
}

#[test]
fn receive_and_loaded_resolve_pdf_indices_with_preceding_whiteboards_without_thrash() {
    let img_32 = || egui::ColorImage::filled([32, 32], Color32::WHITE);

    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                // Start presentation requesting 1-based PDF page 2.
                let mut pr = Presentation::new(ui.ctx(), Arc::new(Vec::new()), 2);
                // 3 whiteboards before PDF page 1 + 1 whiteboard after PDF page 1 = 4 preceding
                // whiteboards before PDF page 2.
                // Deck: [Wb1, Wb2, Wb3, Pdf0, Wb4, Pdf1, Pdf2, Pdf3, Pdf4, Pdf5, Pdf6, Pdf7]
                for id in 1..=3 {
                    pr.store.whiteboards.push(WhiteboardSlide {
                        id,
                        after_pdf_page: 0,
                        grid: false,
                        strokes: Vec::new(),
                    });
                }
                pr.store.whiteboards.push(WhiteboardSlide {
                    id: 4,
                    after_pdf_page: 1,
                    grid: false,
                    strokes: Vec::new(),
                });
                pr
            });
            p.receive(ui.ctx());
            if !p.sizes.is_empty() {
                let rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
                let _ = p.draw_deck_item(ui, rect, p.page);
                if p.page < p.total() {
                    let _ = p.draw_deck_item(ui, rect, p.page + 1);
                }
                if let Some(fp) = p.frozen_deck_page() {
                    let _ = p.draw_deck_item(ui, rect, fp);
                }
            }
        },
        None,
    );

    // Initialize Presentation.
    h.step();

    // Deliver Done::Loaded with 8 PDF pages: start=2 must map to logical deck index 6 (Pdf(1)).
    {
        let p = h.state().as_ref().unwrap();
        p.engine
            .done_sender()
            .send(Done::Loaded {
                doc: p.doc,
                result: Ok((vec![vec2(362.83, 272.13); 8], Vec::new())),
            })
            .unwrap();
    }
    h.step();
    {
        let p = h.state().as_ref().unwrap();
        assert_eq!(
            p.page, 6,
            "Done::Loaded must map start PDF page 2 through deck_index_for_pdf_page to deck 6"
        );
        assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(1)));
        assert!(!p.overview && !p.store.filmstrip);
    }

    // Navigate to deck 8 (Pdf(3), preceded by 4 whiteboards) and freeze on deck 4 (Pdf(0),
    // preceded by 3 whiteboards). Previously `cur = 7` evicted Pdf(3) on arrival in an
    // infinite render/evict loop, and `frz = 3` evicted Pdf(0).
    {
        let p = h.state_mut().as_mut().unwrap();
        p.go(8.0);
        p.frozen_page = Some(DeckItem::Pdf(0));
        assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(3)));
        assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(4)));
        assert_eq!(p.deck_item(4), Some(DeckItem::Pdf(0)));
        p.asked.clear();
    }

    // Frame 1: draw current (Pdf 3), next (Pdf 4), frozen (Pdf 0) -> populates `asked`.
    h.step();
    let requested_keys: Vec<(usize, u32)> = {
        let p = h.state().as_ref().unwrap();
        let mut keys: Vec<_> = p.asked.iter().copied().collect();
        keys.sort_unstable();
        keys
    };
    assert!(
        requested_keys.iter().any(|&(pg, _)| pg == 3)
            && requested_keys.iter().any(|&(pg, _)| pg == 4)
            && requested_keys.iter().any(|&(pg, _)| pg == 0),
        "expected render requests for current (3), next (4), and frozen (0), got {requested_keys:?}"
    );

    // Deliver rendered textures for all requested slides PLUS a far-away slide (Pdf 7, deck 12).
    {
        let p = h.state().as_ref().unwrap();
        let tx = p.engine.done_sender();
        for &(page, sk) in &requested_keys {
            tx.send(Done::Rendered {
                doc: p.doc,
                page,
                scale: sk as f32 / 16.0,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
        }
        tx.send(Done::Rendered {
            doc: p.doc,
            page: 7,
            scale: 1.0,
            dark: false,
            thumb: false,
            image: img_32(),
        })
        .unwrap();
    }

    // Frame 2: receive() caches Pdf 3, 4, 0, evicts far-away Pdf 7, and draw() reuses cache.
    // Several frames drain the per-frame upload cap.
    for _ in 0..3 {
        h.step();
    }
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.rendered(), "current slide Pdf(3) must remain cached");
        for &(page, sk) in &requested_keys {
            assert!(
                p.tex.contains_key(&(page, sk)),
                "active/frozen/next PDF page {page} must NOT be evicted"
            );
        }
        assert!(
            !p.tex.keys().any(|k| k.0 == 7),
            "far-away PDF page 7 should be evicted outside deck window"
        );
        assert!(
            p.asked.is_empty(),
            "zero render/evict thrash expected after textures arrive, got asked={:?}",
            p.asked
        );
    }

    // Frame 3: drawing again must still issue zero new render requests.
    h.step();
    assert!(h.state().as_ref().unwrap().asked.is_empty());

    // When standing on whiteboard deck 3 (Wb3), next slide deck 4 (Pdf 0) must still be kept.
    {
        let p = h.state_mut().as_mut().unwrap();
        p.frozen_page = None;
        p.go(3.0);
        assert_eq!(p.deck_item(p.page), Some(DeckItem::Whiteboard(3)));
        assert_eq!(p.deck_item(p.page + 1), Some(DeckItem::Pdf(0)));
        p.engine
            .done_sender()
            .send(Done::Rendered {
                doc: p.doc,
                page: 0,
                scale: 1.0,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
    }
    let ctx = h.ctx.clone();
    h.state_mut().as_mut().unwrap().receive(&ctx);
    assert!(
        h.state()
            .as_ref()
            .unwrap()
            .tex
            .contains_key(&(0, scale_key(1.0))),
        "next PDF slide Pdf(0) must stay cached while viewing preceding whiteboard"
    );

    // Done::Loaded with out-of-range start (> sizes.len()) must clamp to the last PDF page's
    // deck index rather than landing on a whiteboard or wrong index.
    {
        let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 99);
        for id in 1..=3 {
            p.store.whiteboards.push(WhiteboardSlide {
                id,
                after_pdf_page: 0,
                grid: false,
                strokes: Vec::new(),
            });
        }
        p.engine
            .done_sender()
            .send(Done::Loaded {
                doc: p.doc,
                result: Ok((vec![vec2(362.83, 272.13); 4], Vec::new())),
            })
            .unwrap();
        p.receive(&ctx);
        assert_eq!(p.page, 7);
        assert_eq!(p.deck_item(p.page), Some(DeckItem::Pdf(3)));
    }
}

fn minimal_pdf_bytes(num_pages: usize) -> Vec<u8> {
    // Minimal valid PDF 1.4 with `num_pages` 362x272 Beamer-sized pages.
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = vec![0usize];
    let mut push_obj = |body: &[u8]| -> usize {
        offsets.push(out.len());
        let id = offsets.len() - 1;
        out.extend_from_slice(format!("{id} 0 obj\n").as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
        id
    };
    let pages_id = 1usize;
    // Reserve slot 1 by writing pages after we know kids.
    let mut page_ids = Vec::with_capacity(num_pages);
    // Build objects starting at id 2, then rewrite with exact offsets.
    let mut objs: Vec<Vec<u8>> = vec![Vec::new()]; // index 0 -> id 1 (Pages)
    for _ in 0..num_pages {
        let content = b"q 1 1 1 rg 0 0 362 272 re f Q";
        let content_obj = format!(
            "<< /Length {} >>\nstream\n{}\nendstream",
            content.len(),
            std::str::from_utf8(content).unwrap()
        )
        .into_bytes();
        objs.push(content_obj);
        let content_id = objs.len();
        let page_obj = format!(
                "<< /Type /Page /Parent {pages_id} 0 R /MediaBox [0 0 362 272] /Contents {content_id} 0 R >>"
            )
            .into_bytes();
        objs.push(page_obj);
        page_ids.push(objs.len());
    }
    let kids: String = page_ids
        .iter()
        .map(|id| format!("{id} 0 R"))
        .collect::<Vec<_>>()
        .join(" ");
    objs[0] = format!("<< /Type /Pages /Count {num_pages} /Kids [{kids}] >>").into_bytes();
    objs.push(format!("<< /Type /Catalog /Pages {pages_id} 0 R >>").into_bytes());
    let catalog_id = objs.len();
    for body in &objs {
        push_obj(body);
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
    for off in &offsets[1..] {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root {catalog_id} 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            offsets.len()
        )
        .as_bytes(),
    );
    out
}

#[test]
fn deck_item_freeze_and_timings_invariant_across_whiteboard_insert_delete() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    // Freeze audience on slide 3 (DeckItem::Pdf(2)) and record timings on Pdf(0) and Pdf(2).
    p.page = 3;
    p.toggle_freeze();
    assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
    assert_eq!(p.audience_page(), 3);
    p.slide_timings.insert(DeckItem::Pdf(0), 12.0);
    p.slide_timings.insert(DeckItem::Pdf(2), 45.0);

    // Browse back to slide 1 and insert a whiteboard after slide 1.
    // Deck becomes [Pdf(0), Wb(1), Pdf(1), Pdf(2)].
    p.page = 1;
    p.insert_whiteboard_after_current();
    let wb_id = p
        .current_whiteboard_id()
        .expect("on newly inserted whiteboard");
    assert_eq!(p.total(), 4);
    assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
    assert_eq!(
        p.audience_page(),
        4,
        "frozen Pdf(2) must follow its shifted deck position 4"
    );
    assert_eq!(p.slide_elapsed(4), 45.0);
    assert_eq!(p.slide_elapsed(1), 12.0);

    // Remove the whiteboard: frozen Pdf(2) returns to deck 3 and timings remain intact.
    p.remove_whiteboard(wb_id);
    assert_eq!(p.total(), 3);
    assert_eq!(p.frozen_page, Some(DeckItem::Pdf(2)));
    assert_eq!(p.audience_page(), 3);
    assert_eq!(p.slide_elapsed(3), 45.0);

    // Freezing on a whiteboard and then deleting that whiteboard clears `frozen_page`.
    p.page = 1;
    p.insert_whiteboard_after_current();
    let wb2 = p.current_whiteboard_id().unwrap();
    p.frozen_page = None;
    p.toggle_freeze();
    assert_eq!(p.frozen_page, Some(DeckItem::Whiteboard(wb2)));
    p.remove_whiteboard(wb2);
    assert_eq!(p.frozen_page, None);
}

#[test]
fn whiteboard_lands_directly_after_the_current_slide() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    let wb_at = |p: &Presentation, n: usize| match p.deck_item(n) {
        Some(DeckItem::Whiteboard(id)) => Some(id),
        _ => None,
    };
    p.page = 3;
    p.insert_whiteboard_after_current();
    let a = p.current_whiteboard_id().unwrap();
    // Back on slide 3: the newest board goes before the older one with the same anchor.
    p.page = 3;
    p.insert_whiteboard_after_current();
    let b = p.current_whiteboard_id().unwrap();
    assert_eq!((wb_at(&p, 4), wb_at(&p, 5)), (Some(b), Some(a)));
    // On the first of two boards: the new one lands between them.
    p.page = 4;
    p.insert_whiteboard_after_current();
    let c = p.current_whiteboard_id().unwrap();
    assert_eq!(
        (wb_at(&p, 4), wb_at(&p, 5), wb_at(&p, 6)),
        (Some(b), Some(c), Some(a))
    );
}

#[test]
fn dark_stage_applies_local_ui_style_without_mutating_global_context() {
    let mut h = egui_kittest::Harness::builder()
        .with_size([1180.0, 740.0])
        .with_theme(egui::Theme::Light)
        .with_context_setup(|ctx| {
            crate::theme::install_fonts(ctx);
            crate::theme::apply(ctx, &crate::theme::LIGHT);
        })
        .build_ui_state(
            |ui, state: &mut (Option<Presentation>, bool, Color32)| {
                let p = state.0.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.store.force_dark = true;
                    pr.view_menu_open = true;
                    pr
                });
                p.presenter_ui(ui, &crate::theme::LIGHT);
                state.1 = ui.visuals().dark_mode;
                state.2 = ui.visuals().panel_fill;
            },
            (None, false, Color32::TRANSPARENT),
        );
    assert_eq!(h.ctx.theme(), egui::Theme::Light);
    h.run_steps(2);
    let (_, dark_inside_presenter, panel_fill) = *h.state();
    assert!(
        dark_inside_presenter,
        "presenter UI should render with dark visuals when force_dark is set"
    );
    assert_eq!(panel_fill, crate::theme::DARK.app);
    assert_eq!(
        h.ctx.theme(),
        egui::Theme::Light,
        "BUG-088: global egui::Context theme must remain Light when presenter uses Dark stage"
    );
    assert!(
        !h.ctx.global_style().visuals.dark_mode,
        "BUG-088: global Light style visuals must remain untouched"
    );
}

#[test]
fn debounced_atomic_flush_drop_and_visible_save_error_banner() {
    let tmp = crate::testing::tempdir().unwrap();
    let ctx = egui::Context::default();
    let path = tmp.path().join(data::PRESENTER_FILE);

    {
        let mut p = Presentation::with_project(
            &ctx,
            Arc::new(Vec::new()),
            1,
            Some(tmp.path().to_path_buf()),
            None,
        );
        p.sizes = vec![vec2(362.0, 272.0); 2];
        p.store.target_minutes = Some(15);
        p.mark_store_dirty();
        // Within the 400 ms debounce window, debounced flush must NOT hit disk yet.
        p.flush_store_debounced(Some(&ctx));
        assert!(
            !path.exists(),
            "BUG-090: flush_store_debounced should wait for debounce"
        );

        // Simulate elapsed debounce interval -> snapshots the store and hands it to the
        // background writer.
        p.store_dirty_since =
            Some(Instant::now() - STORE_FLUSH_DEBOUNCE - Duration::from_millis(20));
        p.flush_store_debounced(Some(&ctx));
        assert!(!p.store_dirty);
        let until = Instant::now() + Duration::from_secs(5);
        while !path.exists() {
            assert!(Instant::now() < until, "the background write never landed");
            p.flush_store_now();
            std::thread::sleep(Duration::from_millis(10));
        }
        p.flush_store_now();
        assert!(
            p.store_error.is_none(),
            "a successful background write clears the error"
        );

        // Dirty change + rehearsal timing flushes immediately on Drop (`BUG-090` + `WF-8`).
        p.store.filmstrip = true;
        p.slide_timings.insert(DeckItem::Pdf(0), 75.0);
        p.mark_store_dirty();
    }
    let reloaded = PresenterStore::load(tmp.path());
    assert!(
        reloaded.filmstrip,
        "Drop must flush dirty store immediately"
    );
    assert_eq!(
        reloaded.last_rehearsal.as_ref().map(|r| r.total_secs),
        Some(75)
    );

    // Malformed presenter.json surfaces a visible error banner and refuses to overwrite.
    let bad_dir = crate::testing::tempdir().unwrap();
    let bad_lemmata = bad_dir.path().join(".lemmata");
    std::fs::create_dir_all(&bad_lemmata).unwrap();
    std::fs::write(bad_lemmata.join("presenter.json"), "{ invalid json").unwrap();
    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = Presentation::with_project(
                    ui.ctx(),
                    Arc::new(Vec::new()),
                    1,
                    Some(bad_dir.path().to_path_buf()),
                    None,
                );
                pr.sizes = vec![vec2(362.0, 272.0); 2];
                pr
            });
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);
    assert!(h.state().as_ref().unwrap().store_error.is_some());
    assert!(
        h.query_by_label("Dismiss save error").is_some(),
        "BUG-090: presenter UI should display error banner when store load/save fails"
    );
}

#[test]
fn bare_c_is_ignored_while_shift_c_clears_and_ctrl_z_restores() {
    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.commit_stroke_on_slide(
                    1,
                    StrokePath {
                        color: PenColor::Crimson,
                        width: 0.005,
                        highlighter: false,
                        points: vec![[0.1, 0.1], [0.3, 0.3]],
                    },
                );
                pr.commit_stroke_on_slide(
                    1,
                    StrokePath {
                        color: PenColor::Sky,
                        width: 0.005,
                        highlighter: false,
                        points: vec![[0.4, 0.4], [0.6, 0.6]],
                    },
                );
                pr
            });
            p.keys(ui.ctx(), true);
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.step();
    assert_eq!(h.state().as_ref().unwrap().store.annotations[&1].len(), 2);

    // Bare C must NOT clear annotations (`BUG-091`).
    h.key_press(egui::Key::C);
    h.step();
    assert_eq!(
        h.state().as_ref().unwrap().store.annotations[&1].len(),
        2,
        "unmodified C key must never wipe slide annotations"
    );

    // Shift+C clears annotations and records them in the per-slide undo stack.
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::C);
    h.step();
    assert!(
        !h.state().as_ref().unwrap().has_strokes_on_slide(1),
        "Shift+C should clear slide annotations"
    );
    assert!(
        h.state().as_ref().unwrap().can_undo_slide(1),
        "Undo should remain available immediately after clearing"
    );

    // Ctrl+Z / Cmd+Z restores the cleared strokes.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.step();
    assert_eq!(
        h.state().as_ref().unwrap().store.annotations[&1].len(),
        2,
        "Ctrl+Z must restore cleared annotations"
    );

    // A second Ctrl+Z undoes the last single stroke.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Z);
    h.step();
    assert_eq!(h.state().as_ref().unwrap().store.annotations[&1].len(), 1);
}

#[test]
fn wf8_new_with_console_swap_viewports_and_reload_pdf_drift() {
    let ctx = egui::Context::default();
    let pdf_3 = Arc::new(minimal_pdf_bytes(3));
    let pdf_2 = Arc::new(minimal_pdf_bytes(2));

    let p_plain = Presentation::new(&ctx, pdf_3.clone(), 1);
    assert!(!p_plain.presenter);

    let mut p = Presentation::new_with_console(&ctx, pdf_3.clone(), 1, true);
    assert!(p.presenter);
    p.sizes = vec![vec2(362.0, 272.0); 3];
    p.initial_loaded = true;
    p.page = 3;
    p.timer.toggle();
    p.store.notes.insert(1, "Edited custom note".into());
    p.tex_notes.insert(1, "Old tex note 1".into());
    p.tex_notes.insert(2, "Old tex note 2".into());
    p.commit_stroke_on_slide(
        1,
        StrokePath {
            color: PenColor::Amber,
            width: 0.006,
            highlighter: false,
            points: vec![[0.2, 0.2], [0.5, 0.5]],
        },
    );
    p.store.whiteboards.push(WhiteboardSlide {
        id: 1,
        after_pdf_page: 1,
        grid: true,
        strokes: Vec::new(),
    });
    p.invalidate_deck_cache();
    // Deck is [Pdf(0), Wb(1), Pdf(1), Pdf(2)]; stand on Pdf(2) at deck index 4.
    p.page = 4;

    // Reloading with a 2-page PDF reports drift asynchronously (engine worker → receive),
    // shows a toast, clamps page, preserves timer/annotations/whiteboards/edited notes, and
    // refreshes unedited `.tex` notes.
    let mut new_tex = HashMap::new();
    new_tex.insert(1, "New tex note 1".into());
    new_tex.insert(2, "Updated tex note 2".into());
    let warning = p.reload_pdf(&ctx, pdf_2.clone(), new_tex);
    assert!(warning.is_none());
    p.engine
        .done_sender()
        .send(Done::Loaded {
            doc: p.doc,
            result: Ok((vec![vec2(362.0, 272.0); 2], Vec::new())),
        })
        .unwrap();
    p.receive(&ctx);
    assert!(
        p.status_toast.is_some(),
        "drift toast should appear in presenter console"
    );
    assert_eq!(p.sizes.len(), 2);
    assert_eq!(p.total(), 3, "2 PDF pages + 1 preserved whiteboard");
    assert_eq!(p.page, 3, "page should clamp to new deck total");
    assert!(p.timer.running, "timer must stay running across reload_pdf");
    assert_eq!(
        p.store.annotations[&1].len(),
        1,
        "annotations must survive reload_pdf"
    );
    assert_eq!(
        p.store.whiteboards.len(),
        1,
        "whiteboards must survive reload_pdf"
    );
    assert_eq!(p.effective_note(1), Some("Edited custom note"));
    assert_eq!(p.effective_note(3), Some("Updated tex note 2"));

    // Reloading with identical page count reports no drift.
    p.status_toast = None;
    let no_drift = p.reload_pdf(&ctx, pdf_2, HashMap::new());
    assert!(no_drift.is_none());
    p.engine
        .done_sender()
        .send(Done::Loaded {
            doc: p.doc,
            result: Ok((vec![vec2(362.0, 272.0); 2], Vec::new())),
        })
        .unwrap();
    p.receive(&ctx);
    assert!(p.status_toast.is_none());

    // Swapping viewports via `X` toggles role without setting presenter_fullscreen_dirty, and
    // toggling fullscreen while swapped does NOT overwrite persisted `store.presenter_fullscreen`.
    assert!(!p.swapped_viewports);
    p.presenter_fullscreen_dirty = false;
    p.toggle_presenter_fullscreen();
    assert!(p.store.presenter_fullscreen);
    p.presenter_fullscreen_dirty = false;

    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let pr = state.get_or_insert_with(|| {
                let mut x = test_presentation(ui.ctx());
                x.presenter = true;
                x.store.presenter_fullscreen = true;
                x.presenter_fullscreen = true;
                x
            });
            pr.keys(ui.ctx(), true);
            pr.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.step();
    h.key_press(egui::Key::X);
    h.step();
    {
        let pr = h.state().as_ref().unwrap();
        assert!(
            pr.swapped_viewports,
            "X key should toggle swapped_viewports"
        );
        assert!(
            !pr.presenter_fullscreen_dirty,
            "swapping viewports must not toggle OS fullscreen"
        );
    }
    // Toggling fullscreen while swapped must not overwrite unswapped `store.presenter_fullscreen`.
    h.state_mut()
        .as_mut()
        .unwrap()
        .toggle_presenter_fullscreen();
    assert!(h.state().as_ref().unwrap().store.presenter_fullscreen);

    // Rehearsal summary reflects slide timings and target duration.
    {
        let pr = h.state_mut().as_mut().unwrap();
        pr.store.target_minutes = Some(3);
        pr.slide_timings.insert(DeckItem::Pdf(0), 20.0);
        pr.slide_timings.insert(DeckItem::Pdf(1), 130.0);
        pr.slide_timings.insert(DeckItem::Pdf(2), 30.0);
        let summary = pr.rehearsal_summary();
        assert_eq!(summary.total_secs, 180);
        assert_eq!(summary.target_minutes, Some(3));
        assert_eq!(summary.top_over_budget(3), vec![(2, 130, 60)]);
        pr.flush_store();
        assert_eq!(pr.store.last_rehearsal, Some(summary));
    }
}

#[test]
fn total_matches_build_deck_before_load_and_deck_cache_avoids_loop_rebuilds() {
    let ctx = egui::Context::default();
    let mut p = Presentation::new(&ctx, Arc::new(Vec::new()), 1);
    // Whiteboards with after_pdf_page >= 1 are omitted by build_deck(0); total() must agree (`BUG-170`).
    p.store.whiteboards.push(WhiteboardSlide {
        id: 1,
        after_pdf_page: 2,
        grid: false,
        strokes: Vec::new(),
    });
    assert_eq!(p.store.build_deck(0).len(), 0);
    assert_eq!(p.total(), 0);

    p.store.whiteboards.push(WhiteboardSlide {
        id: 2,
        after_pdf_page: 0,
        grid: false,
        strokes: Vec::new(),
    });
    assert_eq!(p.store.build_deck(0).len(), 1);
    assert_eq!(p.total(), 1);

    // Rendering Overview and Filmstrip across 60 slides must reuse cached Vec<DeckItem> (`BUG-174`).
    let mut h = crate::testing::cpu_harness_state(
        [1200.0, 760.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let pr = state.get_or_insert_with(|| {
                let mut x = Presentation::new(ui.ctx(), Arc::new(Vec::new()), 1);
                x.sizes = vec![vec2(362.0, 272.0); 60];
                x.overview = true;
                x.store.filmstrip = true;
                x
            });
            pr.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(4);
    assert_eq!(
        h.state().as_ref().unwrap().deck_cache.borrow().rebuilds,
        1,
        "BUG-174: deck_items must be built once and cached across overview/filmstrip frames"
    );
}

#[test]
fn audience_hud_suppressed_while_pointer_tools_drag_into_bottom_bar() {
    for tool in [
        StageTool::Laser,
        StageTool::Spotlight,
        StageTool::Zoom,
        StageTool::Pen,
        StageTool::Highlighter,
    ] {
        let mut h = crate::testing::cpu_harness_state(
            [1200.0, 740.0],
            crate::theme::DARK,
            move |ui, state: &mut (Option<Presentation>, bool)| {
                let p = state.0.get_or_insert_with(|| {
                    let mut pr = test_presentation(ui.ctx());
                    pr.tool = tool;
                    pr
                });
                stage::audience_ui(p, ui.ctx(), &crate::theme::DARK, &mut state.1);
            },
            (None, true),
        );
        h.run_steps(2);

        // Start pressing on the slide center, then drag into the bottom HUD region.
        let start = pos2(600.0, 370.0);
        let bottom_hud = pos2(600.0, 740.0 - 32.0);
        h.input_mut().events.push(egui::Event::PointerMoved(start));
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: start,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();

        h.input_mut()
            .events
            .push(egui::Event::PointerMoved(bottom_hud));
        h.step();
        assert!(
            h.query_by_label("Presenter").is_none(),
            "BUG-176: audience HUD must stay suppressed while {tool:?} drags near bottom"
        );
        {
            let p = h.state().0.as_ref().unwrap();
            let active = p.pointer_uv.is_some() || p.active_stroke.is_some();
            assert!(
                active,
                "BUG-176: {tool:?} must remain active when dragging over bottom HUD area"
            );
        }
    }
}

#[test]
fn notes_edit_uses_draft_buffer_so_unchanged_cancel_never_shadows_tex_notes() {
    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.tex_notes.insert(1, "Original tex note".into());
                pr
            });
            p.keys(ui.ctx(), true);
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);

    // Enter edit mode via "Edit" button.
    h.get_by_label("Edit").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.editing_notes);
        assert_eq!(p.notes_draft, "Original tex note");
        assert!(
            !p.store.notes.contains_key(&1),
            "BUG-177: entering edit mode must not eagerly write into store.notes"
        );
    }

    // Press Esc without making any edits.
    h.key_press(egui::Key::Escape);
    h.run_steps(2);
    {
        let p = h.state_mut().as_mut().unwrap();
        assert!(!p.editing_notes);
        assert!(
            !p.store.notes.contains_key(&1),
            "BUG-177: cancelling unchanged must not shadow future .tex notes"
        );
        assert!(!p.store_dirty);
        // Future .tex update flows through cleanly.
        p.tex_notes.insert(1, "Updated from .tex rebuild".into());
        assert_eq!(p.effective_note(1), Some("Updated from .tex rebuild"));
    }

    // Entering edit mode and actually modifying the draft commits to `store.notes`.
    h.get_by_label("Edit").click();
    h.run_steps(2);
    {
        let p = h.state_mut().as_mut().unwrap();
        p.notes_draft.push_str(" (edited)");
        p.notes_draft_dirty = true;
    }
    h.get_by_label("Done").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(!p.editing_notes);
        assert_eq!(
            p.store.notes.get(&1).map(String::as_str),
            Some("Updated from .tex rebuild (edited)")
        );
        assert!(p.store_dirty);
    }
}

#[test]
fn zoom_lens_updates_last_used_and_keeps_six_rendered_sizes_per_page() {
    assert_eq!(MAX_RENDERED_SIZES_PER_PAGE, 6);
    let img_32 = || egui::ColorImage::filled([32, 32], Color32::WHITE);

    let mut h = crate::testing::cpu_harness_state(
        [1200.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                pr.tool = StageTool::Zoom;
                pr.pointer_uv = Some([0.5, 0.5]);
                pr.pointer_at = Some(Instant::now());
                pr.pointer_source = Some("presenter-stage");
                pr
            });
            p.receive(ui.ctx());
            let slide_rect = Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 300.0));
            p.paint_overlays(ui, slide_rect, 1, true);
        },
        None,
    );
    h.step();

    // Capture the scale requested by paint_zoom_lens on page 0.
    let zoom_key = {
        let p = h.state().as_ref().unwrap();
        *p.asked
            .iter()
            .find(|k| k.0 == 0)
            .expect("paint_zoom_lens should request a high-res scale")
    };

    // Deliver the zoom texture first (oldest timestamp), then 5 other scales (total 6).
    {
        let p = h.state().as_ref().unwrap();
        let tx = p.engine.done_sender();
        tx.send(Done::Rendered {
            doc: p.doc,
            page: 0,
            scale: zoom_key.1 as f32 / 16.0,
            dark: false,
            thumb: false,
            image: img_32(),
        })
        .unwrap();
        for s in [0.5_f32, 0.75, 1.0, 1.25, 1.5] {
            if scale_key(s) == zoom_key.1 {
                continue;
            }
            tx.send(Done::Rendered {
                doc: p.doc,
                page: 0,
                scale: s,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
        }
    }
    // Step runs receive() (keeps all 6 across frames due to the upload cap) and paint_overlays()
    // (paint_zoom_lens touches zoom_key's last_used!).
    for _ in 0..3 {
        h.step();
    }
    let zoom_used_after_paint = {
        let p = h.state().as_ref().unwrap();
        assert_eq!(
            p.tex.len(),
            6,
            "BUG-178: all 6 rendered sizes must stay cached"
        );
        p.tex[&zoom_key].1
    };
    let min_other_used = h
        .state()
        .as_ref()
        .unwrap()
        .tex
        .iter()
        .filter(|&(k, _)| *k != zoom_key)
        .map(|(_, (_, u))| *u)
        .min()
        .unwrap();
    assert!(
        zoom_used_after_paint > min_other_used,
        "BUG-178: paint_zoom_lens must bump last_used on cache hit"
    );

    // Delivering a 7th scale evicts the oldest OTHER scale while preserving the active zoom texture.
    {
        let p = h.state().as_ref().unwrap();
        p.engine
            .done_sender()
            .send(Done::Rendered {
                doc: p.doc,
                page: 0,
                scale: 1.75,
                dark: false,
                thumb: false,
                image: img_32(),
            })
            .unwrap();
    }
    h.step();
    let p = h.state().as_ref().unwrap();
    assert_eq!(p.tex.len(), 6);
    assert!(
        p.tex.contains_key(&zoom_key),
        "BUG-178: active zoom lens texture must not be evicted"
    );
}

#[test]
fn wf8_swap_key_ignored_while_presenter_console_closed() {
    let mut h = crate::testing::cpu_harness_state(
        [1180.0, 740.0],
        crate::theme::LIGHT,
        |ui, state: &mut Option<Presentation>| {
            let pr = state.get_or_insert_with(|| test_presentation(ui.ctx()));
            pr.keys(ui.ctx(), false);
        },
        None,
    );
    h.step();
    assert!(!h.state().as_ref().unwrap().presenter);
    assert!(!h.state().as_ref().unwrap().swapped_viewports);

    // Pressing X on the audience viewport while Presenter Console is closed must not arm
    // `swapped_viewports` for a subsequent P press.
    h.key_press(egui::Key::X);
    h.step();
    {
        let pr = h.state().as_ref().unwrap();
        assert!(
            !pr.swapped_viewports,
            "X must not arm swapped_viewports while presenter console is closed"
        );
        assert_eq!(
            pr.status_toast.as_ref().map(|(s, _)| s.as_str()),
            Some("Open Presenter Console (P) to swap screens")
        );
    }

    // Opening Presenter Console with P later must open unswapped.
    h.key_press(egui::Key::P);
    h.step();
    {
        let pr = h.state().as_ref().unwrap();
        assert!(pr.presenter);
        assert!(!pr.swapped_viewports);
    }
}

#[test]
fn wf8_set_tex_notes_clears_deleted_notes_and_syncs_unedited_draft() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    p.tex_notes.insert(1, "Initial note".into());
    p.tex_notes.insert(2, "Second note".into());
    p.editing_notes = true;
    p.notes_draft_slide = Some(1);
    p.notes_draft = "Initial note".into();
    p.notes_draft_initial = "Initial note".into();
    p.notes_draft_dirty = false;

    // Updating `.tex` notes refreshes an unedited open draft.
    let mut updated = BTreeMap::new();
    updated.insert(1, "Rebuilt note".into());
    p.set_tex_notes(updated);
    assert_eq!(p.effective_note(1), Some("Rebuilt note"));
    assert_eq!(p.effective_note(2), None);
    assert_eq!(p.notes_draft, "Rebuilt note");
    assert_eq!(p.notes_draft_initial, "Rebuilt note");

    // Passing an empty map clears all deleted `\note{...}` entries and empties unedited draft.
    p.set_tex_notes(BTreeMap::new());
    assert!(p.tex_notes.is_empty());
    assert_eq!(p.effective_note(1), None);
    assert_eq!(p.notes_draft, "");
    assert_eq!(p.notes_draft_initial, "");

    // A dirty draft being typed by the user must NOT be clobbered by async `.tex` refresh.
    p.notes_draft = "In-progress user edit".into();
    p.notes_draft_dirty = true;
    let mut rebuilt = BTreeMap::new();
    rebuilt.insert(1, "Background rebuild note".into());
    p.set_tex_notes(rebuilt);
    assert_eq!(
        p.tex_notes.get(&1).map(String::as_str),
        Some("Background rebuild note")
    );
    assert_eq!(p.notes_draft, "In-progress user edit");
}

#[test]
fn presentation_textures_count_into_the_process_wide_budget() {
    let ctx = egui::Context::default();
    let p = Presentation::new(&ctx, Arc::new(Vec::new()), 1);
    assert!(
        p.tex_shared.same_accountant(&TexBudget::shared()),
        "the presenter must share the accountant of the viewer tabs"
    );
}

fn presenter_harness(
    setup: impl Fn(&mut Presentation) + 'static,
) -> egui_kittest::Harness<'static, Option<Presentation>> {
    let mut h = crate::testing::cpu_harness_state(
        [1200.0, 760.0],
        crate::theme::LIGHT,
        move |ui, state: &mut Option<Presentation>| {
            let p = state.get_or_insert_with(|| {
                let mut pr = test_presentation(ui.ctx());
                setup(&mut pr);
                pr
            });
            p.presenter_ui(ui, &crate::theme::LIGHT);
        },
        None,
    );
    h.run_steps(2);
    h
}

#[test]
fn timer_header_starts_pauses_resets_and_switches_between_elapsed_and_countdown() {
    use egui_kittest::kittest::NodeT;
    let mut h = presenter_harness(|_| {});

    // The mode is said in words, and with no talk length "countdown" asks for one instead of
    // doing nothing.
    assert!(
        h.query_all_by_label("Switch to countdown (now elapsed)")
            .next()
            .is_some()
    );
    h.get_by_label("Switch to countdown (now elapsed)").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.target_menu_open, "the talk-length picker opened");
        assert!(!p.store.countdown, "no target: still counting up");
    }

    // Pick 10 minutes: the timer counts down from there.
    h.get_by_label("10m").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert_eq!(p.store.target_minutes, Some(10));
        assert!(p.store.countdown && !p.target_menu_open);
        assert_eq!(p.timer_readout().text, "10:00");
        assert_eq!(p.timer_readout().caption, "REMAINING");
    }
    assert!(
        h.query_all_by_label("Switch to elapsed time (now remaining)")
            .next()
            .is_some()
    );
    h.get_by_label("Switch to elapsed time (now remaining)")
        .click();
    h.run_steps(2);
    assert!(!h.state().as_ref().unwrap().store.countdown);
    assert_eq!(
        h.state().as_ref().unwrap().timer_readout().caption,
        "ELAPSED"
    );

    // Start, pause, resume and reset from the header buttons.
    h.get_by_label("Start").click();
    h.run_steps(2);
    assert!(h.state().as_ref().unwrap().timer.running);
    h.get_by_label("Pause").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(!p.timer.running && p.timer.started.is_some());
    }
    assert!(h.query_all_by_label("Resume").next().is_some());
    h.get_by_label("Reset timer (R)").click();
    h.run_steps(2);
    {
        let p = h.state().as_ref().unwrap();
        assert!(p.timer.started.is_none() && p.timer.elapsed() == 0.0);
    }
    assert!(h.query_all_by_label("Start").next().is_some());
    let _ = h.get_by_label("Start").accesskit_node();
    crate::testing::assert_ui_geometry(&h, "presenter timer header");
}

#[test]
fn turning_the_talk_length_off_returns_the_timer_to_counting_up() {
    let mut h = presenter_harness(|p| {
        p.store.target_minutes = Some(20);
        p.store.countdown = true;
    });
    assert_eq!(
        h.state().as_ref().unwrap().timer_readout().caption,
        "REMAINING"
    );
    h.get_by_label("20 min talk").click();
    h.run_steps(2);
    h.get_by_label("Off").click();
    h.run_steps(2);
    let p = h.state().as_ref().unwrap();
    assert_eq!(p.store.target_minutes, None);
    assert!(!p.store.countdown);
    assert_eq!(p.timer_readout().caption, "ELAPSED");
}

#[test]
fn the_next_slide_preview_names_its_place_and_flags_a_new_section() {
    let mut h = presenter_harness(|p| {
        p.sections.insert(1, "Introduction".into());
        p.sections.insert(2, "Method".into());
    });
    assert!(
        h.query_all_by_label("Next slide 2 of 3").next().is_some(),
        "the position is announced"
    );
    assert!(
        h.query_all_by_label("New section").next().is_some(),
        "slide 2 opens a section"
    );
    h.state_mut().as_mut().unwrap().go(2.0);
    h.run_steps(2);
    assert!(h.query_all_by_label("Next slide 3 of 3").next().is_some());
    assert!(
        h.query_all_by_label("New section").next().is_none(),
        "slide 3 is still in Method"
    );
    h.state_mut().as_mut().unwrap().go(3.0);
    h.run_steps(2);
    assert!(
        h.query_all_by_label_contains("Next slide").next().is_none(),
        "nothing follows the last slide"
    );
    crate::testing::assert_ui_geometry(&h, "presenter next card");
}

#[test]
fn the_next_preview_follows_each_slides_own_aspect_ratio() {
    let ctx = egui::Context::default();
    let mut p = test_presentation(&ctx);
    p.sizes = vec![vec2(400.0, 300.0), vec2(1600.0, 900.0), vec2(0.0, 0.0)];
    assert!((p.slide_aspect(1) - 4.0 / 3.0).abs() < 1e-3);
    assert!((p.slide_aspect(2) - 16.0 / 9.0).abs() < 1e-3);
    assert!(
        (p.slide_aspect(3) - 4.0 / 3.0).abs() < 1e-3,
        "a bad size falls back"
    );
    assert!(
        (p.slide_aspect(9) - 4.0 / 3.0).abs() < 1e-3,
        "past the end too"
    );
}

#[test]
fn ink_colours_are_labelled_buttons_and_the_picked_one_is_selected() {
    use egui_kittest::kittest::NodeT;
    let is_on = |n: &egui_kittest::Node<'_>| {
        matches!(
            n.accesskit_node().toggled(),
            Some(egui::accesskit::Toggled::True)
        )
    };
    let mut h = presenter_harness(|p| p.toggle_tool(StageTool::Pen));
    assert_eq!(h.state().as_ref().unwrap().tool, StageTool::Pen);
    for color in PenColor::ALL {
        assert!(
            h.query_all_by_label(color.label()).next().is_some(),
            "{} is announced",
            color.label()
        );
    }
    let on = h.state().as_ref().unwrap().pen_color;
    let other = PenColor::ALL.into_iter().find(|c| *c != on).unwrap();
    assert!(is_on(&h.get_by_label(on.label())));
    assert!(!is_on(&h.get_by_label(other.label())));
    h.get_by_label(other.label()).click();
    h.run_steps(2);
    assert_eq!(h.state().as_ref().unwrap().pen_color, other);
    assert!(is_on(&h.get_by_label(other.label())));
    crate::testing::assert_ui_geometry(&h, "presenter ink controls");
}

#[test]
fn the_notes_text_buttons_step_and_switch_off_at_the_ends() {
    use egui_kittest::kittest::NodeT;
    let mut h = presenter_harness(|p| {
        p.tex_notes.insert(1, "- a talking point".into());
        p.store.notes_font_size = 26.0;
    });
    h.get_by_label("A+").click();
    h.run_steps(2);
    assert_eq!(h.state().as_ref().unwrap().store.notes_font_size, 28.0);
    assert!(
        h.get_by_label("A+").accesskit_node().is_disabled(),
        "no larger than the largest"
    );
    h.get_by_label("A−").click();
    h.run_steps(2);
    assert_eq!(h.state().as_ref().unwrap().store.notes_font_size, 26.0);
    assert!(!h.get_by_label("A+").accesskit_node().is_disabled());
}
