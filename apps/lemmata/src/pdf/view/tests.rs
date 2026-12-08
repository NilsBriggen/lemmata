use super::*;
use egui_kittest::kittest::{NodeT, Queryable};

#[test]
fn empty_query_drops_indexed_search_text() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("search"));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.search_text.insert(0, (vec!['a'], vec![0]));
    view.decorating.insert(0);
    view.search("", false);
    assert!(view.search_text.is_empty());
    assert!(view.decorating.is_empty());
}

#[test]
fn out_of_order_page_hits_stay_sorted() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("hits"));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.shown = 1;
    view.query = "ab".into();
    for n in [2usize, 0] {
        let y = n as f32 * 100.0;
        let glyphs = vec![
            Glyph {
                text: "a".into(),
                rect: Rect::from_min_size(pos2(0.0, y), vec2(10.0, 10.0)),
            },
            Glyph {
                text: "b".into(),
                rect: Rect::from_min_size(pos2(10.0, y), vec2(10.0, 10.0)),
            },
        ];
        view.deco.insert(n, (glyphs, Vec::new()));
        view.search_text
            .insert(n, folded_search_text("ab", vec![Some(0), Some(1)]));
        view.find_page_hits(n);
    }
    assert_eq!(
        view.hits.iter().map(|h| h.page).collect::<Vec<_>>(),
        vec![0, 2]
    );
}

#[test]
fn page_step_moves_whole_spread_rows() {
    let r = |x: f32, y: f32| Rect::from_min_size(pos2(x, y), vec2(10.0, 10.0));
    // Rows: [0], [1 2], [3 4]
    let rects = [
        r(5.0, 0.0),
        r(0.0, 20.0),
        r(10.0, 20.0),
        r(0.0, 40.0),
        r(10.0, 40.0),
    ];
    assert_eq!(row_step_target(&rects, 1, true), 3);
    assert_eq!(row_step_target(&rects, 2, true), 3);
    assert_eq!(row_step_target(&rects, 4, true), 4);
    assert_eq!(row_step_target(&rects, 4, false), 1);
    assert_eq!(row_step_target(&rects, 3, false), 1);
    assert_eq!(row_step_target(&rects, 1, false), 0);
    assert_eq!(row_step_target(&rects, 0, false), 0);
}

#[cfg(target_os = "linux")]
fn pdf_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .unwrap()
        .filter_map(|entry| {
            let name = std::fs::read_to_string(entry.ok()?.path().join("comm")).ok()?;
            name.starts_with("pdf-").then_some(())
        })
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn unloaded_views_start_no_pdf_workers() {
    let views: Vec<_> = (0..8)
        .map(|i| PdfView::new(&egui::Context::default(), egui::Id::unique(i)))
        .collect();
    assert!(views.iter().all(|v| v.engine.is_none()));
    drop(views);
}

#[cfg(target_os = "linux")]
#[test]
fn loaded_viewers_share_the_bounded_pdf_pool() {
    let mut views: Vec<_> = (0..10)
        .map(|i| PdfView::new(&egui::Context::default(), egui::Id::unique(i)))
        .collect();
    for view in &mut views {
        view.load(vec![0]);
    }
    assert!(pdf_threads() <= 3);
    drop(views);
}

#[test]
fn unchanged_geometry_is_laid_out_once() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("layout"));
    view.pages = vec![vec2(600.0, 800.0), vec2(600.0, 800.0)];
    view.client = vec2(900.0, 700.0);
    view.relayout();
    view.relayout();
    assert_eq!(view.relayout_calls, 1);
    view.set_fit(Fit::Zoom(2.0));
    view.relayout();
    assert_eq!(view.relayout_calls, 2);
}

fn thousand_page_view(layout: Layout) -> PdfView {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("large-pdf"));
    view.pages = vec![vec2(600.0, 800.0); 1_000];
    view.layout = layout;
    view.fit = Fit::Zoom(0.5);
    view.shown = 1;
    view.sent = 1;
    view
}

fn pdf_harness(view: PdfView) -> egui_kittest::Harness<'static, PdfView> {
    let p = crate::theme::LIGHT;
    egui_kittest::Harness::builder()
        .with_size([800.0, 600.0])
        .with_context_setup(move |ctx| {
            crate::theme::install_fonts(ctx);
            crate::theme::apply(ctx, &p);
        })
        .wgpu()
        .build_ui_state(
            move |ui, view: &mut PdfView| {
                view.show(ui, &p);
            },
            view,
        )
}

#[test]
fn virtualized_pdf_ranges_match_full_geometry_scans() {
    for layout in [Layout::Single, Layout::Spread, Layout::SpreadFirst] {
        let mut view = thousand_page_view(layout);
        for (i, page) in view.pages.iter_mut().enumerate() {
            page.y += (i % 3) as f32 * 100.0;
        }
        view.client = vec2(900.0, 700.0);
        view.relayout();
        for y in [0.0, 500.0, 20_000.0, 500_000.0, 900_000.0] {
            let area = Rect::from_min_size(pos2(0.0, y), vec2(900.0, 373.0));
            let expected: Vec<_> = view
                .rects
                .iter()
                .enumerate()
                .filter(|(_, r)| r.bottom() > area.min.y && r.top() < area.max.y)
                .map(|(i, _)| i)
                .collect();
            let actual: Vec<_> = view
                .vertical_page_range(area)
                .filter(|&i| area.intersects(view.rects[i]))
                .collect();
            assert_eq!(actual, expected);
            assert_eq!(
                view.page_after(y - 7.0),
                view.rects.iter().position(|r| r.bottom() > y - 7.0)
            );
        }
    }
}

#[test]
fn thumbnail_geometry_preserves_scroll_extent_and_is_cached() {
    let mut view = thousand_page_view(Layout::Single);
    view.pages[2].y = 1_000.0;
    let (rects, content) = view.thumbnail_geometry(176.0);
    let expected: f32 = view
        .pages
        .iter()
        .map(|size| 176.0 * size.y / size.x + 28.0)
        .sum();
    assert_eq!(content, expected);
    assert_eq!(rects.len(), view.pages.len());
    assert_eq!(rects[3].min.y, rects[2].max.y + 10.0);
    let (cached, _) = view.thumbnail_geometry(176.0);
    assert!(Arc::ptr_eq(&rects, &cached));
    let (resized, resized_content) = view.thumbnail_geometry(100.0);
    assert!(!Arc::ptr_eq(&rects, &resized));
    assert!(resized_content < content);
    view.shown += 1;
    let (replacement, _) = view.thumbnail_geometry(100.0);
    assert!(!Arc::ptr_eq(&resized, &replacement));
}

#[test]
fn unchanged_pdf_frames_visit_only_nearby_pages() {
    for layout in [Layout::Single, Layout::Spread, Layout::SpreadFirst] {
        let mut h = pdf_harness(thousand_page_view(layout));
        h.run();
        PDF_PAGE_VISITS.store(0, Ordering::Relaxed);
        h.step();
        assert!(PDF_PAGE_VISITS.load(Ordering::Relaxed) < 100, "{layout:?}");
    }
}

#[test]
#[ignore]
fn unchanged_frames_in_a_1000_page_pdf_stay_fast() {
    let mut h = pdf_harness(thousand_page_view(Layout::Single));
    h.run();
    let mut frames: Vec<_> = (0..50)
        .map(|_| {
            let start = std::time::Instant::now();
            h.step();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    frames.sort_by(f64::total_cmp);
    eprintln!(
        "1k-page unchanged PDF: median {:.3} ms, p95 {:.3} ms",
        frames[25], frames[47]
    );
}

fn decorate(view: &mut PdfView, doc: u64, page: usize, text: &str) {
    let glyph = Glyph {
        text: text.into(),
        rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(5.0, 10.0)),
    };
    view.engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Decorated {
            doc,
            page,
            glyphs: vec![glyph],
            links: Vec::new(),
        })
        .unwrap();
}

#[test]
fn non_search_decorations_do_not_build_or_reinsert_search_text() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("search-lifecycle"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.sent = 1;
    PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, Ordering::Relaxed));
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert_eq!(PDF_PAGE_TEXT_CALLS.with(|c| c.load(Ordering::Relaxed)), 0);
    assert!(view.search_text.is_empty());
    view.search("hit", false);
    assert_eq!(view.hits.len(), 1);
    view.clear_search();
    PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, Ordering::Relaxed));
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert_eq!(PDF_PAGE_TEXT_CALLS.with(|c| c.load(Ordering::Relaxed)), 0);
    assert!(view.search_text.is_empty());
}

#[test]
fn pdf_search_returns_early_hits_and_reuses_page_text() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("search"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 200];
    view.shown = 1;
    view.sent = 1;
    view.search("hit", false);
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert!(!view.hits.is_empty(), "page 1 must not wait for page 200");

    for page in 1..200 {
        decorate(&mut view, 1, page, "other");
        view.receive(&ctx);
    }
    PDF_PAGE_TEXT_CALLS.with(|c| c.store(0, std::sync::atomic::Ordering::Relaxed));
    view.search("hit", false);
    view.search("hit", false);
    assert_eq!(
        PDF_PAGE_TEXT_CALLS.with(|c| c.load(std::sync::atomic::Ordering::Relaxed)),
        0
    );
}

#[test]
fn pdf_search_handles_completion_order_queries_and_replacement() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("search-life"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.shown = 1;
    view.sent = 1;
    view.search("hit", false);
    decorate(&mut view, 1, 2, "hit");
    view.receive(&ctx);
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert_eq!(view.hits.iter().map(|h| h.page).collect::<Vec<_>>(), [0, 2]);
    view.search_step(1);
    assert_eq!(view.match_index, 1);
    view.search_step(1);
    assert_eq!(view.match_index, 2);
    view.search_step(1);
    assert_eq!(view.match_index, 1, "navigation wraps to the first hit");
    view.search_step(1);
    assert_eq!(view.match_index, 2, "and back to the second");

    view.search("other", false);
    assert!(view.hits.is_empty());
    view.search("İ", false);
    decorate(&mut view, 1, 1, "İ");
    view.receive(&ctx);
    assert_eq!(
        view.hits.len(),
        1,
        "case-expanding characters still match without corrupting the glyph map"
    );

    view.clear_search();
    view.clear_textures();
    view.search("hit", false);
    decorate(&mut view, 2, 0, "hit");
    view.receive(&ctx);
    assert!(view.hits.is_empty(), "stale document IDs are ignored");
    view.engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Loaded {
            doc: 1,
            result: Ok((view.pages.clone(), Vec::new())),
        })
        .unwrap();
    view.receive(&ctx);
    assert!(view.hits.is_empty());
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert_eq!(view.hits.len(), 1);
    view.clear_search();
    assert!(view.search_text.is_empty());
}

#[test]
fn pdf_error_state_is_visible_and_preserves_old_pages() {
    let harness = |view: PdfView| {
        let p = crate::theme::LIGHT;
        egui_kittest::Harness::builder()
            .with_size([800.0, 600.0])
            .with_context_setup(move |ctx| {
                crate::theme::install_fonts(ctx);
                crate::theme::apply(ctx, &p);
            })
            .wgpu()
            .build_ui_state(
                move |ui, view: &mut PdfView| {
                    view.show(ui, &p);
                },
                view,
            )
    };
    let ctx = egui::Context::default();
    let mut broken = PdfView::new(&ctx, egui::Id::unique("broken"));
    broken.error = Some("This PDF could not be read".into());
    let mut h = harness(broken);
    h.run();
    h.get_by_label("This PDF could not be read");

    let mut older = PdfView::new(&ctx, egui::Id::unique("older"));
    older.pages = vec![vec2(600.0, 800.0)];
    older.error = Some("The new PDF could not be read".into());
    let mut h = harness(older);
    h.run();
    h.get_by_label("The new PDF could not be read");
    assert_eq!(h.state().page_count(), 1);
}

#[test]
fn inactive_page_textures_are_bounded() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("textures"));
    for page in 0..40 {
        let make = |size| Tex {
            handle: ctx.load_texture(
                format!("test-{page}-{size}"),
                egui::ColorImage::filled([size, size], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            scale: 1.0,
            dark: false,
            doc: 0,
        };
        view.tex.insert(page, make(1));
        view.thumbs.insert(page, make(1));
        view.asked.insert((page, false));
        view.asked.insert((page, true));
    }
    assert_eq!(PdfView::texture_bytes(&view.tex), 160);
    view.rects = (0..40)
        .map(|page| Rect::from_min_size(pos2(0.0, page as f32 * 900.0), vec2(600.0, 800.0)))
        .collect();
    view.client = vec2(900.0, 700.0);
    view.scroll_y = 19.0 * 900.0;
    view.current_page = 20;
    view.bound_texture_map(true, 24);
    view.bound_texture_map(false, 24);
    assert!(view.tex.len() <= 6);
    assert!(view.thumbs.len() <= 6);
    assert!(view.tex.contains_key(&19));
    assert!(view.thumbs.contains_key(&19));
    assert!(!view.tex.contains_key(&0));
    assert!(!view.asked.contains(&(0, false)));
    assert!(!view.asked.contains(&(0, true)));

    view.tex.insert(
        39,
        Tex {
            handle: ctx.load_texture(
                "large-dpi",
                egui::ColorImage::filled([2, 2], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            scale: 2.0,
            dark: false,
            doc: 0,
        },
    );
    assert_eq!(PdfView::texture_bytes(&view.tex), 40);
    view.bound_texture_map(true, 0);
    assert!(
        view.tex.contains_key(&19),
        "the visible page is never evicted"
    );
}

#[test]
fn thumbnail_memory_stays_bounded_during_repeated_rebuilds() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("thumb-reloads"));
    view.rects = (0..100)
        .map(|page| Rect::from_min_size(pos2(0.0, page as f32 * 900.0), vec2(600.0, 800.0)))
        .collect();
    view.client = vec2(900.0, 700.0);
    view.scroll_y = 50.0 * 900.0;
    view.current_page = 51;
    for revision in 0..50 {
        for page in 0..100 {
            view.thumbs.insert(
                page,
                Tex {
                    handle: ctx.load_texture(
                        format!("thumb-{revision}-{page}"),
                        egui::ColorImage::filled([1, 1], Color32::WHITE),
                        egui::TextureOptions::LINEAR,
                    ),
                    scale: 1.0,
                    dark: false,
                    doc: revision,
                },
            );
        }
        view.bound_texture_map(false, 64);
        assert!(view.thumbs.len() <= 16);
    }
}

#[test]
fn pinch_zoom_keeps_the_pointer_over_the_same_document_point() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("zoom"));
    view.pages = vec![vec2(400.0, 400.0)];
    view.shown = 1;
    view.fit = Fit::Zoom(1.0);
    view.jump = Some(Jump::Offset(vec2(100.0, 100.0)));
    let mut h = egui_kittest::Harness::builder()
        .with_size([300.0, 300.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();
    assert_eq!(h.state().scroll_y, 100.0);
    let pointer = pos2(150.0, 150.0);
    let viewport = (pointer - h.state().last_scroll_min).to_pos2();
    let (_, local, _) = h
        .state()
        .anchor_at(viewport, vec2(h.state().scroll_x, h.state().scroll_y))
        .unwrap();
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pointer));
    h.input_mut().events.push(egui::Event::Zoom(2.0));
    // Must settle in a single frame with zero lag.
    h.step();
    let expected = h.state().rects[0].min + local.to_vec2() * h.state().scales[0] - viewport;
    assert!(
        (h.state().scroll_x - expected.x).abs() < 0.01
            && (h.state().scroll_y - expected.y).abs() < 0.01,
        "single-frame zoom in: scroll ({}, {}); expected {expected:?}; fit {:?}, scales {:?}",
        h.state().scroll_x,
        h.state().scroll_y,
        h.state().fit,
        h.state().scales
    );
    h.input_mut().events.push(egui::Event::Zoom(0.5));
    h.step();
    let expected = h.state().rects[0].min + local.to_vec2() * h.state().scales[0] - viewport;
    assert!(
        (h.state().scroll_x - expected.x).abs() < 0.01
            && (h.state().scroll_y - expected.y).abs() < 0.01,
        "single-frame zoom out: scroll ({}, {}); expected {expected:?}",
        h.state().scroll_x,
        h.state().scroll_y
    );
}

#[test]
fn windows_ctrl_wheel_zoom_stays_anchored_on_every_single_frame() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("win-zoom"));
    view.pages = vec![vec2(600.0, 800.0); 5];
    view.shown = 1;
    view.fit = Fit::Width;
    let mut h = egui_kittest::Harness::builder()
        .with_size([500.0, 400.0])
        .with_pixels_per_point(1.5)
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();
    // Scroll down to page 3 and pre-populate its texture to verify zoom never evicts it.
    let p2_top = h.state().rects[2].top();
    let p2_scale = h.state().scales[2] * 1.5;
    h.state_mut().jump = Some(Jump::Offset(vec2(0.0, p2_top)));
    let ctx = h.ctx.clone();
    h.state_mut().tex.insert(
        2,
        Tex {
            handle: ctx.load_texture(
                "page-2-test",
                egui::ColorImage::filled([4, 4], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            scale: p2_scale,
            dark: false,
            doc: 1,
        },
    );
    h.step();

    let pointer = pos2(320.0, 180.0);
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pointer));
    h.step();

    let viewport = (pointer - h.state().last_scroll_min).to_pos2();
    let (anchor_page, anchor_local, _) = h
        .state()
        .anchor_at(viewport, vec2(h.state().scroll_x, h.state().scroll_y))
        .unwrap();
    assert_eq!(anchor_page, 2);

    // Simulate Windows WM_MOUSEWHEEL + MK_CONTROL (LineDelta smoothed across ~20 frames by egui).
    let mut prev_scale = h.state().scales[anchor_page];
    for frame in 0..30 {
        if frame == 0 || frame == 4 || frame == 8 {
            h.input_mut().events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, 1.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
            });
        }
        h.step();
        let st = h.state();
        let scale = st.scales[anchor_page];
        assert!(
            scale + 1e-5 >= prev_scale,
            "frame {frame}: scale oscillated backwards ({prev_scale} -> {scale})"
        );
        prev_scale = scale;
        assert!(
            st.tex.contains_key(&anchor_page),
            "frame {frame}: current page texture was evicted during zoom"
        );
        let screen = st.last_scroll_min.to_vec2()
            + st.rects[anchor_page].min.to_vec2()
            + anchor_local.to_vec2() * scale
            - vec2(st.scroll_x, st.scroll_y);
        // Once zoomed wide enough to scroll horizontally, x must also stay pinned to pointer.
        assert!(
            (screen.y - pointer.y).abs() < 0.05,
            "frame {frame}: vertical spasm! anchor screen={screen:?} pointer={pointer:?} scroll=({}, {})",
            st.scroll_x,
            st.scroll_y
        );
        if st.scroll_x > 0.5 {
            assert!(
                (screen.x - pointer.x).abs() < 0.05,
                "frame {frame}: horizontal spasm! anchor screen={screen:?} pointer={pointer:?} scroll=({}, {})",
                st.scroll_x,
                st.scroll_y
            );
        }
    }
    assert!(prev_scale > 1.0, "zoom should have increased noticeably");

    // Now zoom back out with Windows LineDelta notches and verify zero oscillation.
    for frame in 0..30 {
        if frame == 0 || frame == 4 || frame == 8 {
            h.input_mut().events.push(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: vec2(0.0, -1.0),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Unknown,
                modifiers: egui::Modifiers::CTRL | egui::Modifiers::COMMAND,
            });
        }
        h.step();
        let st = h.state();
        let scale = st.scales[anchor_page];
        assert!(
            scale <= prev_scale + 1e-5,
            "zoom-out frame {frame}: scale oscillated ({prev_scale} -> {scale})"
        );
        prev_scale = scale;
        let screen = st.last_scroll_min.to_vec2()
            + st.rects[anchor_page].min.to_vec2()
            + anchor_local.to_vec2() * scale
            - vec2(st.scroll_x, st.scroll_y);
        assert!(
            (screen.y - pointer.y).abs() < 0.05,
            "zoom-out frame {frame}: vertical spasm! anchor screen={screen:?} pointer={pointer:?}"
        );
    }
}

#[test]
fn zoom_cancels_active_smooth_scroll_without_fighting() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("smooth-cancel"));
    view.pages = vec![vec2(600.0, 800.0); 5];
    view.shown = 1;
    view.fit = Fit::Zoom(1.0);
    let mut h = egui_kittest::Harness::builder()
        .with_size([500.0, 400.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();
    // Start an animated jump to page 5, advance 2 frames, then zoom.
    h.state_mut().goto_page(5);
    h.step();
    h.step();
    let pointer = pos2(250.0, 200.0);
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pointer));
    h.input_mut().events.push(egui::Event::Zoom(1.5));
    h.step();
    let after_zoom = (h.state().scroll_x, h.state().scroll_y);
    assert!(h.state().smooth_scroll.is_none());
    // Advancing further frames must NOT drift back toward page 5.
    for frame in 0..10 {
        h.step();
        assert!(
            (h.state().scroll_y - after_zoom.1).abs() < 0.01,
            "frame {frame}: smooth scroll fought zoom ({} vs {})",
            h.state().scroll_y,
            after_zoom.1
        );
    }
}

/// What clicking a link to `url` in a one-page view emits.
fn click_link(url: &str) -> Option<Event> {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("links"));
    view.pages = vec![vec2(100.0, 100.0)];
    view.rects = vec![Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0))];
    view.scales = vec![1.0];
    view.deco.insert(
        0,
        (
            Vec::new(),
            vec![Link {
                rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 100.0)),
                target: Target::Url(url.into()),
            }],
        ),
    );
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let emitted = seen.clone();
    let mut h = egui_kittest::Harness::builder()
        .with_size([100.0, 100.0])
        .with_context_setup(crate::theme::install_fonts)
        .build_ui_state(
            move |ui, view: &mut PdfView| {
                if let Some(event) = view.show(ui, &crate::theme::LIGHT) {
                    *emitted.lock().unwrap() = Some(event);
                }
            },
            view,
        );
    h.input_mut()
        .events
        .push(egui::Event::PointerMoved(pos2(50.0, 50.0)));
    h.run();
    for pressed in [true, false] {
        h.input_mut().events.push(egui::Event::PointerButton {
            pos: pos2(50.0, 50.0),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
    }
    seen.lock().unwrap().take()
}

#[test]
fn a_pdf_web_or_email_link_emits_an_open_url_event() {
    for url in ["https://example.com", "mailto:me@uni.edu"] {
        assert!(
            matches!(click_link(url), Some(Event::OpenUrl(u)) if u == url),
            "{url}"
        );
    }
}

fn glyph(text: &str, x: f32) -> Glyph {
    Glyph {
        text: text.into(),
        rect: Rect::from_min_size(pos2(x, 0.0), vec2(5.0, 10.0)),
    }
}

#[test]
fn a_selection_can_run_over_two_pages() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("two-pages"));
    view.deco.insert(
        0,
        (
            vec![glyph("a", 0.0), glyph("b", 5.0), glyph("c", 10.0)],
            vec![],
        ),
    );
    view.deco
        .insert(1, (vec![glyph("d", 0.0), glyph("e", 5.0)], vec![]));
    view.selection = Some(((0, 1), (1, 0)));
    assert_eq!(view.selected_text(), "bc\nd");
    // Dragged upwards, the same text.
    view.selection = Some(((1, 0), (0, 1)));
    assert_eq!(view.selected_text(), "bc\nd");
}

/// Ctrl+A over a real three-page PDF whose later pages were never on screen: Ctrl+C waits
/// for their text and copies all three.
#[test]
fn select_all_copies_pages_never_shown() {
    let d = crate::testing::tempdir().unwrap();
    std::fs::write(
            d.path().join("t.tex"),
            "\\documentclass{article}\\begin{document}Alpha\\newpage Beta\\newpage Gamma\\end{document}",
        )
        .unwrap();
    let built = std::process::Command::new("pdflatex")
        .args(["-interaction=nonstopmode", "t.tex"])
        .current_dir(d.path())
        .output();
    if !built.is_ok_and(|o| o.status.success()) {
        return; // no TeX here
    }
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("select-all"));
    view.load(std::fs::read(d.path().join("t.pdf")).unwrap());
    let mut h = pdf_harness(view);
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while h.state().page_count() < 3 {
        assert!(std::time::Instant::now() < until, "the PDF never loaded");
        h.run();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        !h.state().deco.contains_key(&2),
        "page 3 was on screen, so this tests nothing"
    );
    // A click gives the pages focus; then the keys, as a user presses them.
    let at = egui::pos2(400.0, 300.0);
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
    }
    // Ctrl+A and Ctrl+C in one frame: on a slow machine a late click or drag would clear a
    // selection made a frame earlier.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.event(egui::Event::Copy);
    h.run();
    assert_eq!(h.state().selection, Some(((0, 0), (2, usize::MAX))));
    let s = h.state();
    assert!(
        s.copy_waiting || !s.selected_text().is_empty(),
        "the copy wasn't taken: focus {}, layers {:?}, asked {:?}",
        s.focused,
        s.deco.keys().collect::<Vec<_>>(),
        s.decorating
    );
    while h.state().copy_waiting {
        assert!(
            std::time::Instant::now() < until,
            "the text layers never came"
        );
        h.run();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let text = h.state().selected_text();
    for word in ["Alpha", "Beta", "Gamma"] {
        assert!(
            text.contains(word),
            "{word} missing from {text:?}: selection {:?}, layers {:?}, asked {:?}, shown {}",
            h.state().selection,
            h.state().deco.keys().collect::<Vec<_>>(),
            h.state().decorating,
            h.state().shown
        );
    }
}

#[test]
fn the_current_search_match_stays_put_as_earlier_pages_arrive() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("match"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.shown = 1;
    view.sent = 1;
    view.search("hit", false);
    decorate(&mut view, 1, 2, "hit");
    view.receive(&ctx);
    view.search_step(1);
    assert_eq!((view.match_index, view.hits[0].page), (1, 2));
    decorate(&mut view, 1, 0, "hit");
    view.receive(&ctx);
    assert_eq!(view.hits.len(), 2);
    assert_eq!(view.hits[view.match_index - 1].page, 2);
}

#[test]
fn a_far_jump_drops_the_renders_asked_for_pages_left_behind() {
    let mut view = thousand_page_view(Layout::Single);
    view.pages.truncate(400);
    let mut h = pdf_harness(view);
    h.run();
    let epoch = |h: &egui_kittest::Harness<'_, PdfView>| {
        h.state()
            .engine
            .as_ref()
            .unwrap()
            .epoch
            .load(Ordering::Relaxed)
    };
    let before = epoch(&h);
    let y = h.state().rects[340].top();
    h.state_mut().asked.insert((5, false));
    h.state_mut().jump = Some(Jump::Offset(vec2(0.0, y)));
    for _ in 0..3 {
        h.step();
    }
    assert!(epoch(&h) > before, "the stale renders are cancelled");
    assert!(!h.state().asked.contains(&(5, false)));
    assert!(
        h.state().asked.iter().any(|&(p, thumb)| !thumb && p >= 340),
        "and the pages landed on are asked for again"
    );
}

#[test]
fn a_slow_width_change_keeps_the_place_in_the_document() {
    let mut view = thousand_page_view(Layout::Single);
    view.fit = Fit::Width;
    let mut h = pdf_harness(view);
    h.run();
    h.state_mut().jump = Some(Jump::Offset(vec2(0.0, 300_000.0)));
    h.run();
    let ratio = h.state().scroll_y / h.state().content.y;
    for width in [802.0, 804.0, 806.0] {
        h.set_size(vec2(width, 600.0));
        h.step();
        h.step();
    }
    let now = h.state().scroll_y / h.state().content.y;
    assert!(
        (now - ratio).abs() * h.state().content.y < 50.0,
        "moved from {ratio} to {now}"
    );
}

#[test]
fn multi_box_highlight_merges_same_baseline_and_preserves_wrapped_lines() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("multi-box"));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.client = vec2(800.0, 600.0);
    view.relayout();

    // Three fragments: two on baseline y=200 (within 2pt) and one wrapped to baseline y=220.
    view.show_boxes(
        &ctx,
        1,
        &[
            (160.0, 200.5, 80.0, 12.0),
            (72.0, 200.0, 70.0, 12.0),
            (72.0, 220.0, 110.0, 12.0),
        ],
    );

    let (page, rects) = view.highlighted_rects().expect("highlight present");
    assert_eq!(page, 0);
    assert_eq!(
        rects.len(),
        2,
        "same-baseline fragments merge while distinct lines remain separate: {rects:?}"
    );
    // Top merged line covers x = 72..240, second line covers x = 72..182.
    assert!((rects[0].left() - 72.0).abs() < 1e-3);
    assert!((rects[0].right() - 240.0).abs() < 1e-3);
    assert!(rects[0].top() < rects[1].top());
    assert!((rects[1].left() - 72.0).abs() < 1e-3);
    assert!((rects[1].right() - 182.0).abs() < 1e-3);
}

#[test]
fn out_of_range_highlight_expires_immediately_without_repaint_spin() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("bug-092"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.shown = 1;
    view.sent = 1;
    let mut h = egui_kittest::Harness::builder()
        .with_size([800.0, 600.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();

    // Stale SyncTeX pointing at page 9 of a 3-page PDF must be cleared immediately on draw.
    let hctx = h.ctx.clone();
    h.state_mut().show_box(&hctx, 9, 72.0, 200.0, 100.0, 12.0);
    assert!(h.state().highlighted().is_some());
    h.step();
    assert!(
        h.state().highlighted().is_none(),
        "BUG-092: out-of-range highlight must clear instead of spinning forever"
    );
    // Confirm no 30 ms highlight repaint loop remains scheduled.
    assert!(
        !h.ctx.has_requested_repaint(),
        "BUG-092: cleared highlight must not keep requesting repaints"
    );

    // Also verify shrinking the PDF in Done::Loaded clears an active highlight on a removed page.
    h.state_mut().show_box(&hctx, 3, 72.0, 200.0, 100.0, 12.0);
    assert_eq!(h.state().highlighted().map(|(p, _)| p), Some(2));
    h.state_mut().sent = 2;
    h.state()
        .engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Loaded {
            doc: 2,
            result: Ok((vec![vec2(600.0, 800.0); 2], Vec::new())),
        })
        .unwrap();
    h.state_mut().receive(&hctx);
    assert!(
        h.state().highlighted().is_none(),
        "BUG-092: highlight on removed page must clear on Done::Loaded"
    );
}

#[test]
fn reload_preserves_visual_anchor_and_clears_textures_when_page_count_changes() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-anchor"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 5];
    view.shown = 1;
    view.sent = 1;
    view.fit = Fit::Zoom(1.0);
    let mut h = egui_kittest::Harness::builder()
        .with_size([800.0, 600.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();

    // Scroll to the middle of page 3 (index 2) and attach a cached texture.
    let target_y = h.state().rects[2].top() + 250.0;
    h.state_mut().jump = Some(Jump::Offset(vec2(0.0, target_y)));
    h.step();
    let before_y = h.state().scroll_y;
    assert!((before_y - target_y).abs() < 1.0);

    let hctx = h.ctx.clone();
    let insert_dummy_tex = |v: &mut PdfView, page: usize, doc: u64| {
        v.tex.insert(
            page,
            Tex {
                handle: hctx.load_texture(
                    format!("anchor-tex-{doc}-{page}"),
                    egui::ColorImage::filled([2, 2], Color32::WHITE),
                    egui::TextureOptions::LINEAR,
                ),
                scale: 1.0,
                dark: false,
                doc,
            },
        );
    };
    insert_dummy_tex(h.state_mut(), 2, 1);

    // Reload with SAME page count (5 pages): retains textures and preserves scroll anchor.
    h.state_mut().sent = 2;
    h.state()
        .engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Loaded {
            doc: 2,
            result: Ok((vec![vec2(600.0, 800.0); 5], Vec::new())),
        })
        .unwrap();
    h.step();
    assert!(
        h.state().tex.contains_key(&2),
        "same page count should retain cached textures for flicker-free swap"
    );
    assert!(
        (h.state().scroll_y - before_y).abs() < 0.5,
        "same-count reload drifted vertically: {before_y} -> {}",
        h.state().scroll_y
    );

    // Reload with DIFFERENT page count (8 pages): clears stale textures and STILL preserves
    // exact visual anchor on page 3 without jumping!
    h.state_mut().sent = 3;
    h.state()
        .engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Loaded {
            doc: 3,
            result: Ok((vec![vec2(600.0, 800.0); 8], Vec::new())),
        })
        .unwrap();
    h.step();
    assert!(
        h.state().tex.is_empty(),
        "BD-13: page-count change must clear self.tex to avoid wrong-page flashes"
    );
    assert!(
        (h.state().scroll_y - before_y).abs() < 0.5,
        "BD-13: reload with extra pages must keep page 3 anchored: {before_y} -> {}",
        h.state().scroll_y
    );
}

#[test]
fn highlight_timer_latches_rendered_at_on_texture_arrival_with_hard_cap() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-latch"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.sent = 1;
    let mut h = egui_kittest::Harness::builder()
        .with_size([800.0, 600.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.input_mut().time = Some(10.0);
    h.step();

    // Request highlight at t = 10.0 before page 0 texture has arrived.
    let hctx = h.ctx.clone();
    h.state_mut().show_box(&hctx, 1, 72.0, 200.0, 120.0, 14.0);
    assert!(
        h.state()
            .highlight
            .as_ref()
            .unwrap()
            .2
            .rendered_at
            .is_none()
    );

    // At t = 11.9 (1.9s later, still no texture): highlight must NOT have expired yet.
    h.input_mut().time = Some(11.9);
    h.step();
    assert!(
        h.state().highlighted().is_some(),
        "highlight should wait for page texture before starting 1.8s fade"
    );
    assert!(
        h.state()
            .highlight
            .as_ref()
            .unwrap()
            .2
            .rendered_at
            .is_none()
    );

    // Texture arrives at t = 12.0 -> latches rendered_at = Some(12.0).
    h.input_mut().time = Some(12.0);
    let want_scale = h.state().scales[0] * h.ctx.pixels_per_point();
    h.state()
        .engine
        .as_ref()
        .unwrap()
        .done_sender()
        .send(Done::Rendered {
            doc: 1,
            page: 0,
            scale: want_scale,
            dark: false,
            thumb: false,
            image: egui::ColorImage::filled([4, 4], Color32::WHITE),
        })
        .unwrap();
    h.step();
    assert_eq!(
        h.state().highlight.as_ref().unwrap().2.rendered_at,
        Some(12.0)
    );

    // At t = 13.5 (1.5s after texture arrived, 3.5s total): still visible!
    h.input_mut().time = Some(13.5);
    h.step();
    assert!(h.state().highlighted().is_some());

    // At t = 13.9 (1.9s after texture arrived): faded out cleanly.
    h.input_mut().time = Some(13.9);
    h.step();
    assert!(h.state().highlighted().is_none());

    // Now verify the 4.0s hard cap when texture never arrives (e.g. broken render).
    h.state_mut().tex.clear();
    h.input_mut().time = Some(20.0);
    h.step();
    h.state_mut().show_box(&hctx, 1, 72.0, 200.0, 120.0, 14.0);
    h.input_mut().time = Some(23.5);
    h.step();
    assert!(h.state().highlighted().is_some());
    h.input_mut().time = Some(24.1);
    h.step();
    assert!(
        h.state().highlighted().is_none(),
        "highlight must expire at 4.0s hard cap even if texture never arrives"
    );
}

#[test]
fn smooth_scroll_2d_centers_offscreen_horizontal_highlight_without_fit_width_drift() {
    // Fit::Width: zero horizontal drift.
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("bd-13-2d-fit"));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.fit = Fit::Width;
    view.client = vec2(600.0, 400.0);
    view.relayout();
    view.show_box(&ctx, 1, 450.0, 300.0, 80.0, 12.0);
    match view.jump {
        Some(Jump::Smooth(target)) => {
            assert_eq!(target.x, 0.0, "Fit::Width must not scroll horizontally")
        }
        _ => panic!("expected Jump::Smooth"),
    }

    // Zoomed in (horizontally scrollable): off-screen right-column box centers horizontally.
    view.fit = Fit::Zoom(2.0);
    view.layout_key = None;
    view.relayout();
    view.scroll_x = 0.0;
    view.show_box(&ctx, 1, 450.0, 300.0, 80.0, 12.0);
    match view.jump {
        Some(Jump::Smooth(target)) => assert!(
            target.x > 100.0,
            "zoomed off-screen horizontal box should scroll right, got {target:?}"
        ),
        _ => panic!("expected Jump::Smooth"),
    }
}

#[test]
fn wf6_nav_history_tracks_2d_jumps_dedupes_and_caps_at_50() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("wf6-nav"));
    view.pages = vec![vec2(600.0, 800.0); 80];
    view.shown = 1;
    view.fit = Fit::Zoom(2.0);
    view.client = vec2(600.0, 500.0);
    view.relayout();
    view.scroll_x = 120.0;
    view.scroll_y = 40.0;

    assert!(!view.can_nav_back());
    assert!(!view.can_nav_forward());

    // Jump via goto_page -> pushes initial 2D offset (120, 40).
    view.goto_page(5);
    assert!(view.can_nav_back());
    assert!(!view.can_nav_forward());
    assert_eq!(view.nav_back.len(), 1);
    assert_eq!(view.nav_back[0], vec2(120.0, 40.0));

    // Repeat jump to same page (< 4 px delta) -> deduped.
    view.goto_page(5);
    assert_eq!(view.nav_back.len(), 1);

    // Jump via goto_target (outline/link) -> pushes page 5 offset.
    view.goto_target(&Target::Page {
        index: 9,
        top: Some(100.0),
    });
    assert_eq!(view.nav_back.len(), 2);

    // Jump via show_boxes -> pushes page 10 offset and adjusts horizontal target.
    view.show_boxes(&ctx, 15, &[(450.0, 300.0, 80.0, 12.0)]);
    assert_eq!(view.nav_back.len(), 3);

    // Step back all the way and verify 2D origin (120, 40) is restored.
    assert!(view.nav_back());
    assert!(view.can_nav_forward());
    assert!(view.nav_back());
    assert!(view.nav_back());
    assert!(!view.can_nav_back());
    assert!(!view.nav_back());
    match view.jump {
        Some(Jump::Smooth(target)) => assert_eq!(target, vec2(120.0, 40.0)),
        _ => panic!("expected Jump::Smooth back to 2D origin"),
    }

    // Step forward twice, then a fresh jump clears nav_forward.
    assert!(view.nav_forward());
    assert!(view.nav_forward());
    assert!(view.can_nav_forward());
    view.goto_page(30);
    assert!(
        !view.can_nav_forward(),
        "fresh jump must clear forward history"
    );

    // Cap at NAV_HISTORY_CAP (50).
    for page in 1..=70 {
        view.goto_page(page);
    }
    assert_eq!(view.nav_back.len(), NAV_HISTORY_CAP);
}

#[test]
fn wf6_keyboard_reading_controls_are_gated_by_focus_and_shortcuts() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("wf6-keys"));
    view.pages = vec![vec2(600.0, 800.0); 10];
    view.shown = 1;
    view.fit = Fit::Zoom(1.0);
    let emitted: Arc<std::sync::Mutex<Vec<Event>>> = Default::default();
    let out = emitted.clone();
    let mut h = egui_kittest::Harness::builder()
        .with_size([700.0, 500.0])
        .build_ui_state(
            move |ui, view: &mut PdfView| {
                if let Some(ev) = view.show(ui, &crate::theme::LIGHT) {
                    out.lock().unwrap().push(ev);
                }
            },
            view,
        );
    h.run();

    // While unfocused, keyboard controls must not move scroll or change zoom.
    assert!(!h.state().focused);
    let y0 = h.state().scroll_y;
    h.key_press(egui::Key::PageDown);
    h.key_press(egui::Key::End);
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
    h.run();
    assert_eq!(h.state().scroll_y, y0);
    assert_eq!(h.state().fit, Fit::Zoom(1.0));

    // Click canvas to focus it.
    let center = pos2(350.0, 250.0);
    h.event(egui::Event::PointerMoved(center));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: center,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.run();
    }
    assert!(h.state().focused);

    // ArrowDown / ArrowUp smooth scroll.
    h.key_press(egui::Key::ArrowDown);
    h.run();
    let after_down = h.state().scroll_y;
    assert!(after_down > y0 + 20.0, "ArrowDown should scroll down");
    h.key_press(egui::Key::ArrowUp);
    h.run();
    assert!(
        h.state().scroll_y < after_down - 20.0,
        "ArrowUp should scroll up"
    );

    // PageDown & Space scroll down; Shift+Space & PageUp scroll back up.
    h.key_press(egui::Key::PageDown);
    h.run();
    let after_pgdn = h.state().scroll_y;
    assert!(after_pgdn > 200.0, "PageDown should advance ~viewport");
    h.key_press(egui::Key::Space);
    h.run();
    let after_space = h.state().scroll_y;
    assert!(after_space > after_pgdn + 200.0, "Space should page down");
    h.key_press_modifiers(egui::Modifiers::SHIFT, egui::Key::Space);
    h.run();
    assert!(
        h.state().scroll_y < after_space - 200.0,
        "Shift+Space should page up"
    );
    h.key_press(egui::Key::PageUp);
    h.run();
    assert!(h.state().scroll_y < 20.0, "PageUp should return near top");

    // End / Home jump to last / first page.
    h.key_press(egui::Key::End);
    h.run();
    assert_eq!(h.state().current_page, 10, "End should jump to last page");
    h.key_press(egui::Key::Home);
    h.run();
    assert_eq!(h.state().current_page, 1, "Home should jump to first page");

    // Mod+= / Mod+- / Mod+0 zoom controls.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Equals);
    h.run();
    let Fit::Zoom(zoomed_in) = h.state().fit else {
        panic!("expected Fit::Zoom after Mod+=")
    };
    assert!(zoomed_in > 1.0, "Mod+= should zoom in, got {zoomed_in}");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Minus);
    h.run();
    let Fit::Zoom(zoomed_out) = h.state().fit else {
        panic!("expected Fit::Zoom after Mod+-")
    };
    assert!(zoomed_out < zoomed_in, "Mod+- should zoom out");
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::Num0);
    h.run();
    assert_eq!(
        h.state().fit,
        Fit::Width,
        "Mod+0 should reset to Fit::Width"
    );

    // Mod+L emits Event::FocusPageInput.
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::L);
    h.run();
    assert!(
        emitted
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::FocusPageInput)),
        "Mod+L should emit FocusPageInput"
    );

    // When allow_shortcuts is false (modal/menu open), keys are gated off.
    h.state_mut().allow_shortcuts = false;
    h.key_press(egui::Key::End);
    h.run();
    assert_eq!(
        h.state().current_page,
        1,
        "allow_shortcuts=false must gate keyboard reading controls"
    );
}

#[test]
fn wf7_context_menu_handles_synctex_enabled_and_disabled_tooltip() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("wf7-ctx"));
    view.pages = vec![vec2(400.0, 500.0)];
    view.shown = 1;
    view.fit = Fit::Zoom(1.0);
    view.deco.insert(
        0,
        (
            vec![
                glyph("H", 20.0),
                glyph("e", 25.0),
                glyph("l", 30.0),
                glyph("l", 35.0),
                glyph("o", 40.0),
            ],
            vec![],
        ),
    );
    view.selection = Some(((0, 0), (0, 4)));

    let emitted: Arc<std::sync::Mutex<Vec<Event>>> = Default::default();
    let out = emitted.clone();
    let p = crate::theme::LIGHT;
    let mut h = egui_kittest::Harness::builder()
        .with_size([700.0, 600.0])
        .with_context_setup(move |ctx| {
            crate::theme::install_fonts(ctx);
            crate::theme::apply(ctx, &p);
        })
        .build_ui_state(
            move |ui, view: &mut PdfView| {
                if let Some(ev) = view.show(ui, &p) {
                    out.lock().unwrap().push(ev);
                }
            },
            view,
        );
    h.run();

    let page_pt = pos2(350.0, 200.0);
    let right_click = |h: &mut egui_kittest::Harness<'_, PdfView>| {
        h.event(egui::Event::PointerMoved(page_pt));
        for pressed in [true, false] {
            h.event(egui::Event::PointerButton {
                pos: page_pt,
                button: egui::PointerButton::Secondary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            });
            h.run();
        }
    };

    // SyncTeX enabled: "Add review comment…" emits CommentAt with selected PDF text.
    right_click(&mut h);
    h.get_by_label("Add review comment…").click();
    h.run();
    assert!(
        emitted
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::CommentAt { page: 1, quote, .. } if quote == "Hello")),
        "expected CommentAt with selected quote 'Hello'"
    );

    // SyncTeX enabled: "Jump to source" emits SourceClick(1, x, y).
    emitted.lock().unwrap().clear();
    right_click(&mut h);
    h.get_by_label("Jump to source").click();
    h.run();
    assert!(
        emitted
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, Event::SourceClick(1, ..))),
        "expected SourceClick(1, ..)"
    );

    // SyncTeX disabled: both items are disabled, emit no events, and show clear tooltip on hover.
    emitted.lock().unwrap().clear();
    h.state_mut().set_has_synctex(false);
    right_click(&mut h);
    let jump_node = h.get_by_label("Jump to source");
    let comment_node = h.get_by_label("Add review comment…");
    assert!(
        jump_node.accesskit_node().is_disabled(),
        "Jump to source must be disabled when !has_synctex"
    );
    assert!(
        comment_node.accesskit_node().is_disabled(),
        "Add review comment… must be disabled when !has_synctex"
    );
    comment_node.hover();
    h.run();
    assert!(
        h.query_by_label(SYNCTEX_UNAVAILABLE_TOOLTIP).is_some(),
        "disabled SyncTeX menu item must show tooltip"
    );
    h.get_by_label("Add review comment…").click();
    h.run();
    assert!(
        emitted.lock().unwrap().is_empty(),
        "disabled menu items must not emit events"
    );
}

#[test]
fn bug089_search_indexes_existing_deco_and_jumps_on_async_hit() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("bug-089"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.shown = 1;
    view.sent = 1;
    view.client = vec2(800.0, 600.0);
    view.relayout();

    // Page 0 already decorated before search starts.
    view.deco.insert(0, (vec![glyph("alpha", 10.0)], vec![]));
    view.search("alpha", true);
    assert!(
        !view.decorating.contains(&0),
        "BUG-089: already-decorated page 0 must not be re-dispatched"
    );
    assert_eq!(view.match_count(), 1);
    assert_eq!(view.match_index, 1, "BUG-089: initial hit must select #1");
    assert!(view.jump.is_some(), "BUG-089: initial search must jump");

    // Search a term only on undecorated page 2 -> pending_search_jump fires when page 2 arrives.
    view.jump = None;
    view.decorating.clear();
    view.search("omega", true);
    assert_eq!(view.match_count(), 0);
    assert_eq!(view.match_index, 0);
    assert!(view.is_searching());
    assert!(view.pending_search_jump);

    decorate(&mut view, 1, 1, "beta");
    view.receive(&ctx);
    assert!(view.is_searching());
    assert!(view.pending_search_jump);

    decorate(&mut view, 1, 2, "omega");
    view.receive(&ctx);
    assert!(!view.is_searching());
    assert!(!view.pending_search_jump);
    assert_eq!(view.match_count(), 1);
    assert_eq!(
        view.match_index, 1,
        "BUG-089: first async hit must set match_index = 1 (not 0 of N)"
    );
    assert!(
        view.jump.is_some(),
        "BUG-089: first async hit must trigger jump"
    );
}

#[test]
fn bug169_clearing_selection_cancels_copy_waiting_without_empty_copy() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("bug-169"));
    view.pages = vec![vec2(600.0, 800.0); 2];
    view.shown = 1;
    view.sent = 1;
    view.selection = Some(((0, 0), (1, usize::MAX)));
    view.copy_waiting = true;
    let mut h = egui_kittest::Harness::builder()
        .with_size([700.0, 500.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.step();

    // Click on the PDF canvas -> clears selection AND cancels copy_waiting without copying "".
    let at = pos2(350.0, 250.0);
    h.event(egui::Event::PointerMoved(at));
    for pressed in [true, false] {
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    assert!(h.state().selection.is_none());
    assert!(
        !h.state().copy_waiting,
        "BUG-169: clearing selection must cancel pending copy_waiting"
    );
}

#[test]
fn bug171_set_position_validates_and_clamps_zoom_and_scroll() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("bug-171"));
    view.set_position(&serde_json::json!({ "fit": 0.0, "scroll": -5.0 }));
    assert_eq!(view.fit, Fit::Width, "zero zoom must be rejected");
    assert_eq!(view.pending_ratio, Some((0.0, 0.0)));

    view.set_position(&serde_json::json!({ "fit": -2.5, "scroll": 42.0 }));
    assert_eq!(view.fit, Fit::Width, "negative zoom must be rejected");
    assert_eq!(view.pending_ratio, Some((0.0, 1.0)));

    view.set_position(&serde_json::json!({ "fit": 0.01, "scroll": 0.35 }));
    assert_eq!(view.fit, Fit::Zoom(0.25));
    assert_eq!(view.pending_ratio, Some((0.0, 0.35)));

    view.set_position(&serde_json::json!({ "fit": 99.0 }));
    assert_eq!(view.fit, Fit::Zoom(4.0));

    // Values that overflow f32 to infinity must be rejected cleanly.
    view.pending_ratio = None;
    view.set_position(&serde_json::json!({ "fit": 1e308, "scroll": 1e308 }));
    assert_eq!(view.fit, Fit::Zoom(4.0));
    assert_eq!(view.pending_ratio, None);
}

#[test]
fn closing_the_thumbnail_panel_cancels_its_renders() {
    let ctx = egui::Context::default();
    let mut view = PdfView::new(&ctx, egui::Id::unique("thumb-epoch"));
    view.engine = Some(Engine::new(ctx.clone()));
    view.pages = vec![vec2(600.0, 800.0)];
    view.shown = 1;
    view.sent = 1;
    view.thumbs.insert(
        0,
        Tex {
            handle: ctx.load_texture(
                "thumb",
                egui::ColorImage::filled([1, 1], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            scale: 1.0,
            dark: false,
            doc: 1,
        },
    );
    view.asked.insert((0, true));
    let epoch = |v: &PdfView| {
        v.engine
            .as_ref()
            .unwrap()
            .thumb_epoch
            .load(Ordering::Relaxed)
    };
    let before = epoch(&view);
    let mut h = egui_kittest::Harness::builder()
        .with_size([400.0, 300.0])
        .build_ui_state(
            |ui, view: &mut PdfView| {
                view.show(ui, &crate::theme::LIGHT);
            },
            view,
        );
    h.run();
    assert!(h.state().thumbs.is_empty());
    assert!(!h.state().asked.contains(&(0, true)));
    assert!(
        epoch(h.state()) > before,
        "in-flight thumbnail renders must be cancelled when the panel closes"
    );
}

#[test]
fn search_keeps_hits_for_pages_whose_glyphs_were_pruned() {
    let mut view = PdfView::new(&egui::Context::default(), egui::Id::unique("prune"));
    view.pages = vec![vec2(600.0, 800.0); 3];
    view.rects = (0..3)
        .map(|i| Rect::from_min_size(pos2(0.0, i as f32 * 900.0), vec2(600.0, 800.0)))
        .collect();
    view.shown = 1;
    view.query = "ab".into();
    for n in 0..3 {
        let y = n as f32 * 900.0;
        let glyphs = vec![
            Glyph {
                text: "a".into(),
                rect: Rect::from_min_size(pos2(0.0, y), vec2(10.0, 10.0)),
            },
            Glyph {
                text: "b".into(),
                rect: Rect::from_min_size(pos2(10.0, y), vec2(10.0, 10.0)),
            },
        ];
        view.deco.insert(n, (glyphs, Vec::new()));
        view.search_text
            .insert(n, folded_search_text("ab", vec![Some(0), Some(1)]));
        view.find_page_hits(n);
    }
    view.hits_query = "ab".into();
    assert_eq!(view.hits.len(), 3);

    // Only page 1 stays near the viewport: pages 0 and 2 lose their glyphs but keep
    // their hits and their compact search text.
    view.prune_text_layers(Rect::from_min_size(pos2(0.0, 900.0), vec2(600.0, 800.0)));
    assert_eq!(view.deco.keys().copied().collect::<Vec<_>>(), vec![1]);
    assert_eq!(view.hits.len(), 3);
    assert_eq!(view.search_text.len(), 3);

    // Same query again: pruned pages keep their hits (no drain without glyphs).
    view.find("ab", false);
    assert_eq!(view.hits.len(), 3);
    // A different query starts over: nothing stale survives.
    view.query = "zz".into();
    view.find("zz", false);
    assert!(view.hits.is_empty());
}

#[test]
fn shared_texture_budget_counts_across_views_and_saturates() {
    let ctx = egui::Context::default();
    let budget = TexBudget::new(64);
    let a = PdfView::with_budget(&ctx, egui::Id::unique("budget-a"), budget.clone());
    let b = PdfView::with_budget(&ctx, egui::Id::unique("budget-b"), budget.clone());
    assert!(a.tex_budget.same_accountant(&b.tex_budget));
    a.tex_budget.add(40);
    assert_eq!(b.tex_budget.used(), 40, "views share one accountant");
    assert!(!b.tex_budget.over());
    b.tex_budget.add(40);
    assert!(a.tex_budget.over(), "the cap is on the total, not per view");
    a.tex_budget.release(1000);
    assert_eq!(b.tex_budget.used(), 0, "release saturates at zero");
    // Production views all count into the one process-wide budget.
    let view = PdfView::new(&ctx, egui::Id::unique("budget-shared"));
    assert!(view.tex_budget.same_accountant(&TexBudget::shared()));
}

#[test]
fn shared_budget_evicts_off_screen_textures() {
    let ctx = egui::Context::default();
    let mut view = PdfView::with_budget(&ctx, egui::Id::unique("shared-evict"), TexBudget::new(1));
    view.rects = vec![Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 800.0))];
    view.client = vec2(900.0, 700.0);
    for page in 0..3 {
        let t = Tex {
            handle: ctx.load_texture(
                format!("shared-{page}"),
                egui::ColorImage::filled([1, 1], Color32::WHITE),
                egui::TextureOptions::LINEAR,
            ),
            scale: 1.0,
            dark: false,
            doc: 0,
        };
        view.tex_budget.add(PdfView::texture_bytes_of(&t));
        view.tex.insert(page, t);
    }
    assert!(view.tex_budget.over());
    view.bound_shared_budget();
    assert!(view.tex.contains_key(&0), "the visible page is kept");
    assert_eq!(view.tex.len(), 1, "the rest is given up to the shared cap");
}
