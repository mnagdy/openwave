use super::*;
use egui::{Pos2, RawInput, Rect, Vec2};

#[test]
fn empty_discovery_displays_network_guidance_and_probe_errors() {
    let mut app = App::offline(None, false);
    let (tx, rx) = mpsc::channel();
    app.job = Some(rx);
    tx.send(Ok(Done::Devices(
        vec![],
        vec!["UPnP discovery failed: network unavailable".into()],
    )))
    .unwrap();
    app.poll();
    assert!(app.job.is_none());
    assert!(app.status.contains("Local Network access"));
    assert!(app.status.contains("Connect"));
    assert!(app.error.unwrap().contains("UPnP discovery failed"));
}

fn frame(
    app: &mut App,
    ctx: &egui::Context,
    size: Vec2,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            events,
            ..Default::default()
        },
        |ctx| app.render(ctx),
    )
}
fn text_centre(output: &egui::FullOutput, label: &str) -> Pos2 {
    fn find(shape: &egui::Shape, label: &str) -> Option<Pos2> {
        match shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() / 2.),
            egui::Shape::Vec(shapes) => shapes.iter().find_map(|s| find(s, label)),
            _ => None,
        }
    }
    output
        .shapes
        .iter()
        .find_map(|s| find(&s.shape, label))
        .unwrap_or_else(|| panic!("Missing control: {label}"))
}
fn click(app: &mut App, ctx: &egui::Context, size: Vec2, pos: Pos2) -> egui::FullOutput {
    frame(
        app,
        ctx,
        size,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
    );
    frame(
        app,
        ctx,
        size,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    )
}

#[test]
fn preset_preview_apply_and_undo_use_real_controls_and_invalidate_filters() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, true);
    let size = Vec2::new(1280., 860.);
    let before = app.session.target.clone();
    let _ = frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "More bass");
    let output = click(&mut app, &ctx, size, pos);
    assert_eq!(app.preset_preview, Some(CurvePreset::BassLift));
    assert!(app
        .session
        .target
        .iter()
        .zip(&before)
        .all(|(a, b)| a.db == b.db));
    app.filters.insert(0, vec![1.]);
    let pos = text_centre(&output, "Use More bass");
    click(&mut app, &ctx, size, pos);
    assert!(CurvePreset::BassLift.matches(&app.session.target));
    assert!(app.filters.is_empty());
    assert_eq!(
        (
            app.session.low_hz,
            app.session.high_hz,
            app.session.max_boost_db
        ),
        (30., 500., 0.)
    );
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "Undo last preset");
    click(&mut app, &ctx, size, pos);
    assert!(app
        .session
        .target
        .iter()
        .zip(before)
        .all(|(a, b)| a.db == b.db));
    assert!(app.job.is_none());
}

#[test]
fn next_point_requires_both_speakers_and_does_not_guess_imported_geometry() {
    let mut app = App::offline(None, true);
    app.select_next_placement();
    assert_eq!(app.placement, Placement::Main);
    app.session.measurements[0].placement = Some(Placement::Main);
    app.select_next_placement();
    assert_eq!(app.placement, Placement::Main);
    app.session
        .measurements
        .iter_mut()
        .find(|m| m.channel == 1)
        .unwrap()
        .placement = Some(Placement::Main);
    app.select_next_placement();
    assert_eq!(app.placement, Placement::FrontLeftHigh);
    app.wav_channel = 1;
    app.select_next_placement();
    assert_eq!(app.placement, Placement::FrontLeftHigh);
    let ctx = egui::Context::default();
    design::configure(&ctx);
    app.tab = 1;
    app.placement = Placement::FrontLeftHigh;
    let size = Vec2::new(1280., 860.);
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "Low positions");
    click(&mut app, &ctx, size, pos);
    assert_eq!(app.placement, Placement::FrontLeftLow);
}

fn simulated_response(channel: usize, placement: Placement, included: bool) -> Measurement {
    Measurement {
        channel,
        position: 0,
        placement: Some(placement),
        points: vec![],
        source: "simulated capture".into(),
        included,
        calibration_applied: false,
    }
}

#[test]
fn completed_pair_saves_both_and_advances_independently_of_wav_speaker() {
    let mut app = App::offline(None, false);
    app.wav_channel = 1;
    app.accept_pair(PairCapture {
        measurements: vec![
            simulated_response(0, Placement::Main, false),
            simulated_response(1, Placement::Main, false),
        ],
        failure: None,
    });
    assert_eq!(app.session.measurements.len(), 2);
    assert_eq!(app.placement, Placement::FrontLeftHigh);
    assert_eq!(app.wav_channel, 1);
    assert!(app.status.contains("Review"));
    assert!(app.session.measurements.iter().all(|m| !m.included));
}

#[test]
fn incomplete_pair_preserves_completed_response_and_stays_at_same_position() {
    let mut app = App::offline(None, false);
    app.placement = Placement::BackCenterHigh;
    app.accept_pair(PairCapture {
        measurements: vec![simulated_response(0, Placement::BackCenterHigh, true)],
        failure: Some("Right speaker capture failed".into()),
    });
    assert_eq!(app.session.measurements.len(), 1);
    assert_eq!(app.placement, Placement::BackCenterHigh);
    assert!(app.status.contains("1 of 2"));
    assert!(app.error.unwrap().contains("Right speaker"));
}

#[test]
fn choosing_wav_speaker_does_not_change_position_or_output_routing() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, false);
    app.tab = 1;
    app.placement = Placement::FrontRightHigh;
    app.output_channels = [3, 5];
    app.route = CaptureRoute::Wav;
    let size = Vec2::new(1280., 1000.);
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "Left speaker");
    click(&mut app, &ctx, size, pos);
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "Right speaker");
    click(&mut app, &ctx, size, pos);
    assert_eq!(app.wav_channel, 1);
    assert_eq!(app.placement, Placement::FrontRightHigh);
    assert_eq!(app.output_channels, [3, 5]);
    assert!(app.job.is_none());
}

#[test]
fn measurement_progress_keeps_job_open_until_pair_result() {
    let mut app = App::offline(None, false);
    let (tx, rx) = mpsc::channel();
    app.job = Some(rx);
    app.measuring_pair = true;
    tx.send(Ok(Done::Progress("Measuring left · 1 of 2".into())))
        .unwrap();
    tx.send(Ok(Done::Measurements(PairCapture {
        measurements: vec![
            simulated_response(0, Placement::Main, true),
            simulated_response(1, Placement::Main, true),
        ],
        failure: None,
    })))
    .unwrap();
    app.poll();
    assert!(app.job.is_some());
    assert!(app.measuring_pair);
    assert!(app.status.contains("1 of 2"));
    assert!(app.session.measurements.is_empty());
    app.poll();
    assert!(app.job.is_none());
    assert!(!app.measuring_pair);
    assert_eq!(app.session.measurements.len(), 2);
    assert_eq!(app.placement, Placement::FrontLeftHigh);
}

#[test]
fn stop_test_control_cancels_pair_without_starting_another_job() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, false);
    let (_tx, rx) = mpsc::channel();
    app.job = Some(rx);
    app.measuring_pair = true;
    app.status = "Measuring left · 1 of 2".into();
    let size = Vec2::new(1280., 860.);
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    let pos = text_centre(&output, "Stop test");
    click(&mut app, &ctx, size, pos);
    assert!(app.cancel.load(Ordering::Relaxed));
    assert!(app.job.is_some());
    assert!(app.status.contains("Stopping"));
}

/// Optional deterministic visual snapshots of the actual egui paint output.
/// No window, microphone, device discovery, or amplifier connection is opened.
#[test]
fn render_all_pages_for_visual_review() {
    let destination = std::env::var_os("OPENWAVE_UI_SNAPSHOTS").map(std::path::PathBuf::from);
    if let Some(ref path) = destination {
        std::fs::create_dir_all(path).unwrap();
    }
    for (name, theme, size) in [
        ("light", egui::Theme::Light, Vec2::new(1280., 1000.)),
        ("dark", egui::Theme::Dark, Vec2::new(980., 720.)),
    ] {
        for tab in 0..4 {
            let ctx = egui::Context::default();
            design::configure(&ctx);
            ctx.set_theme(theme);
            let mut app = App::offline(None, true);
            app.tab = tab;
            if tab == 1 {
                app.placement = Placement::BackRightLow;
                app.high_plane = false;
            }
            let mut textures = Vec::new();
            let mut output = None;
            for _ in 0..3 {
                let out = frame(&mut app, &ctx, size, vec![]);
                if destination.is_some() {
                    for (id, delta) in &out.textures_delta.set {
                        let pixels: Vec<[u8; 4]> = match &delta.image {
                            egui::ImageData::Color(c) => {
                                c.pixels.iter().map(Color32::to_array).collect()
                            }
                            egui::ImageData::Font(f) => {
                                f.srgba_pixels(None).map(|c| c.to_array()).collect()
                            }
                        };
                        textures.push(serde_json::json!({ "id": format!("{id:?}"), "size": delta.image.size(), "pos": delta.pos, "pixels": pixels }));
                    }
                }
                output = Some(out);
            }
            let output = output.unwrap();
            assert!(!output.shapes.is_empty());
            assert!(app.job.is_none());
            if tab == 1 {
                let review = text_centre(&output, "Listening area");
                let progress = text_centre(&output, "0 of 13 positions recorded");
                assert!(
                    review.x < size.x && progress.x < size.x,
                    "Position header overflows {name} window"
                );
            }
            if let Some(ref path) = destination {
                let meshes: Vec<_> = ctx.tessellate(output.shapes, output.pixels_per_point).into_iter().filter_map(|p| {
                    if let egui::epaint::Primitive::Mesh(m) = p.primitive {
                        Some(serde_json::json!({ "clip": [p.clip_rect.min.x, p.clip_rect.min.y, p.clip_rect.max.x, p.clip_rect.max.y], "texture": format!("{:?}", m.texture_id), "indices": m.indices, "vertices": m.vertices.iter().map(|v| serde_json::json!([v.pos.x,v.pos.y,v.uv.x,v.uv.y,v.color.to_array()])).collect::<Vec<_>>() }))
                    } else { None }
                }).collect();
                std::fs::write(path.join(format!("{name}-{tab}.json")), serde_json::to_vec(&serde_json::json!({ "size": [size.x,size.y], "textures": textures, "meshes": meshes })).unwrap()).unwrap();
            }
        }
    }
}

#[test]
fn switching_routes_clears_playback_consent_without_starting_capture() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, false);
    let size = Vec2::new(980., 1400.);
    app.tab = 1;
    frame(&mut app, &ctx, size, vec![]);
    for (label, route) in [
        ("M10 network · experimental", CaptureRoute::Network),
        ("WAV files", CaptureRoute::Wav),
        ("Mac output", CaptureRoute::Mac),
    ] {
        app.play_ack = true;
        app.network_ack = true;
        let output = frame(&mut app, &ctx, size, vec![]);
        click(&mut app, &ctx, size, text_centre(&output, label));
        assert!(app.route == route);
        assert!(!app.network_ack && !app.play_ack && app.job.is_none());
    }
}

#[test]
fn compact_window_keeps_navigation_and_import_accessible() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, false);
    let size = Vec2::new(980., 720.);
    frame(&mut app, &ctx, size, vec![]);
    let output = frame(&mut app, &ctx, size, vec![]);
    let next = text_centre(&output, "Continue to measurement");
    let import = text_centre(&output, "Import measurements…");
    assert!(import.x < size.x && import.y < next.y && next.y < size.y);
    click(&mut app, &ctx, size, next);
    assert_eq!(app.tab, 1);
    let output = frame(&mut app, &ctx, size, vec![]);
    click(&mut app, &ctx, size, text_centre(&output, "Export"));
    assert_eq!(app.tab, 3);
    assert!(app.job.is_none());
}

fn shows(output: &egui::FullOutput, label: &str) -> bool {
    fn contains(shape: &egui::Shape, label: &str) -> bool {
        match shape {
            egui::Shape::Text(t) => t.galley.text() == label,
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| contains(s, label)),
            _ => false,
        }
    }
    output.shapes.iter().any(|s| contains(&s.shape, label))
}

fn screen(app: &mut App, tab: usize) -> egui::FullOutput {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let size = Vec2::new(1150., 1600.);
    app.tab = tab;
    frame(app, &ctx, size, vec![]);
    frame(app, &ctx, size, vec![])
}

fn finish(app: &mut App, done: Done) {
    let (tx, rx) = mpsc::channel();
    tx.send(Ok(done)).unwrap();
    app.job = Some(rx);
    app.poll();
    assert!(app.job.is_none());
}

#[test]
fn live_routes_have_no_speaker_choice_or_duplicate_channel_editors() {
    let mut app = App::offline(None, false);
    app.input = "Microphone".into();
    app.output = "Stereo".into();
    app.outputs.push(audio::AudioInput {
        name: "Stereo".into(),
        channels: 2,
        sample_rate: 48000,
    });
    for route in [CaptureRoute::Mac, CaptureRoute::Network, CaptureRoute::Wav] {
        app.route = route;
        let out = screen(&mut app, 1);
        for label in [
            "Review speaker",
            "Microphone channel",
            "Left output",
            "Right output",
            "Next incomplete position",
            "0 saved responses",
        ] {
            assert!(!shows(&out, label), "Unexpected control {label}");
        }
        assert_eq!(shows(&out, "Recorded speaker"), route == CaptureRoute::Wav);
        assert_eq!(shows(&out, "Left speaker"), route == CaptureRoute::Wav);
        assert_eq!(shows(&out, "Measure point 1"), route == CaptureRoute::Mac);
    }
}

#[test]
fn empty_and_excluded_sessions_allow_target_export_but_no_fir_or_fake_curve() {
    let mut app = App::offline(None, false);
    for excluded in [false, true] {
        if excluded {
            app.session
                .measurements
                .push(simulated_response(1, Placement::Main, false));
        }
        let curve = screen(&mut app, 2);
        assert!(shows(&curve, "Target curve"));
        assert!(!shows(&curve, "Measured average"));
        assert!(!shows(&curve, "Left speaker"));
        assert!(!shows(&curve, "No included measurements for this speaker"));
        let export = screen(&mut app, 3);
        assert!(shows(&export, "Export target curve…"));
        assert!(!shows(&export, "Calculate both filters"));
        assert_eq!(shows(&export, "Review responses"), excluded);
    }
}

#[test]
fn included_curves_and_prepared_filters_are_independent_of_wav_assignment() {
    let mut app = App::offline(None, true);
    app.wav_channel = 1;
    let curve = screen(&mut app, 2);
    assert!(shows(&curve, "Left speaker") && shows(&curve, "Right speaker"));
    assert_eq!(app.averages.len(), 2);
    assert!(shows(&screen(&mut app, 3), "Calculate both filters"));
    let filters = App::calculate_filters(&app.session, vec![0, 1]).unwrap();
    finish(&mut app, filters);
    assert_eq!(app.filters[&0].len(), 4097);
    assert_eq!(app.filters[&1].len(), 4097);
    assert_ne!(app.filters[&0], app.filters[&1]);
    assert!(shows(&screen(&mut app, 3), "Save FIR WAV…"));
    assert!(!shows(&screen(&mut app, 3), "Calculate both filters"));
    for m in &mut app.session.measurements {
        m.included = m.channel == 1;
    }
    app.invalidate();
    assert!(app.filters.is_empty());
    let export = screen(&mut app, 3);
    assert!(!shows(&export, "Left speaker"));
    assert!(shows(&export, "Calculate filter for right speaker"));
    assert!(!shows(&export, "Save FIR WAV…"));
}

#[test]
fn wav_import_prompts_for_missing_side_then_advances() {
    let mut app = App::offline(None, false);
    app.route = CaptureRoute::Wav;
    finish(
        &mut app,
        Done::Measurement(simulated_response(0, Placement::Main, true)),
    );
    assert_eq!(app.placement, Placement::Main);
    assert_eq!(app.wav_channel, 1);
    finish(
        &mut app,
        Done::Measurement(simulated_response(1, Placement::Main, true)),
    );
    assert_eq!(app.placement, Placement::FrontLeftHigh);
}

#[test]
fn position_status_handles_missing_excluded_repeated_and_extra_channels() {
    use PositionState::*;
    let mut captures = vec![simulated_response(2, Placement::Main, true)];
    let status = |items: &[Measurement]| measurement::position_state(items, Placement::Main);
    assert_eq!(status(&captures), Empty);
    captures.push(simulated_response(1, Placement::Main, true));
    assert_eq!(status(&captures), RightOnly);
    captures.push(simulated_response(1, Placement::Main, true));
    assert!(!status(&captures).complete());
    captures.push(simulated_response(0, Placement::Main, false));
    assert_eq!(status(&captures), Review);
    assert!(status(&captures).complete());
    captures.push(simulated_response(0, Placement::Main, true));
    assert_eq!(status(&captures), Included);
    captures.reverse();
    assert_eq!(status(&captures), Included);
}

#[test]
fn preview_must_be_resolved_before_export_and_custom_range_is_identified() {
    let mut app = App::offline(None, true);
    app.preset_preview = Some(CurvePreset::BassLift);
    let export = screen(&mut app, 3);
    assert!(shows(&export, "Keep current target") && !shows(&export, "Export target curve…"));
    app.preset_preview = None;
    app.session.high_hz = 800.;
    assert!(shows(&screen(&mut app, 2), "Custom · 30 – 800 Hz"));
}

#[test]
fn switching_player_clears_network_confirmation_and_refreshing_audio_clears_both() {
    let mut app = App::offline(None, false);
    app.network_ack = true;
    app.transfer_ack = true;
    app.native_endpoint = Some(("previous".into(), 123));
    app.clear_player();
    assert!(!app.network_ack && !app.transfer_ack && app.native_endpoint.is_none());
    app.network_ack = true;
    app.play_ack = true;
    finish(&mut app, Done::Audio(vec![], vec![], None, None));
    assert!(!app.network_ack && !app.play_ack);
}

#[test]
fn full_range_export_shows_native_limits_and_preserves_confirmation_boundary() {
    let mut app = App::offline(None, true);
    app.session.high_hz = 20000.;
    let view = screen(&mut app, 3);
    assert!(shows(&view, "Direct M10 transfer"));
    assert!(shows(
        &view,
        "30–20000 Hz at 44.1 and 48 kHz · 30–15680 Hz at 32 kHz"
    ));
    assert!(shows(&view, "Go to Set up"));
    assert!(!shows(&view, "Send experimental filter to M10"));
    app.session.high_hz = 15554.1123;
    assert!(shows(
        &screen(&mut app, 3),
        "30–15554 Hz at 32, 44.1 and 48 kHz"
    ));
    app.session.max_boost_db = 7.;
    assert!(shows(&screen(&mut app, 3), "Edit correction settings"));
}

#[test]
fn level_priority_is_opt_in_persists_and_clears_transfer_consent() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, true);
    let size = Vec2::new(1150., 1600.);
    app.tab = 3;
    let legacy = serde_json::to_string(&app.session).unwrap();
    assert!(!legacy.contains("native_trim_limit_db"));
    app.session = serde_json::from_str(&legacy).unwrap();
    frame(&mut app, &ctx, size, vec![]);
    let out = frame(&mut app, &ctx, size, vec![]);
    app.transfer_ack = true;
    click(&mut app, &ctx, size, text_centre(&out, "Level priority"));
    assert!(!app.transfer_ack && app.native_package.is_none());
    let mut saved: Session =
        serde_json::from_str(&serde_json::to_string(&app.session).unwrap()).unwrap();
    assert_eq!(saved.native_trim_limit_db, Some(6.));
    for db in [2.9, 12.1, f64::NAN] {
        saved.native_trim_limit_db = Some(db);
        assert!(saved.validate().is_err());
    }
    let out = frame(&mut app, &ctx, size, vec![]);
    assert!(shows(&out, "Max. attenuation"));
    click(&mut app, &ctx, size, text_centre(&out, "Full correction"));
    assert!(app.session.native_trim_limit_db.is_none());
}

#[test]
fn removal_requires_a_second_click_for_the_named_inactive_filter() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let rows = [
        FilterRow {
            index: 0,
            name: "Reference",
            active: true,
            removable: false,
        },
        FilterRow {
            index: 1,
            name: "Stereo",
            active: false,
            removable: true,
        },
    ];
    let mut pending = None;
    let mut draw = |click: Option<Pos2>| {
        let mut confirmed = None;
        let events = if let Some(pos) = click {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            vec![egui::Event::PointerMoved(pos), button(true), button(false)]
        } else {
            vec![]
        };
        let out = ctx.run(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(610., 380.))),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    confirmed = filter_list(ui, "Studio", "127.0.0.1:5000", &rows, &mut pending);
                });
            },
        );
        (out, confirmed)
    };
    for action in ["Cancel", "Remove filter"] {
        let (list, result) = draw(None);
        assert!(result.is_none() && shows(&list, "Active") && !shows(&list, "Remove filter"));
        assert!(draw(Some(text_centre(&list, "Remove…"))).1.is_none());
        let (confirm, result) = draw(None);
        assert!(result.is_none() && shows(&confirm, "Remove “Stereo” from Studio?"));
        assert!(shows(&confirm, "NAD M10 · 127.0.0.1:5000 · Filter index 1"));
        let (_, result) = draw(Some(text_centre(&confirm, action)));
        assert_eq!(result, (action == "Remove filter").then_some(1));
    }
    assert!(pending.is_none());
}

#[test]
fn leaving_setup_or_changing_player_cancels_pending_removal() {
    let mut app = App::offline(None, false);
    app.pending_removal = Some(1);
    app.clear_player();
    assert!(app.pending_removal.is_none());
    app.pending_removal = Some(0);
    screen(&mut app, 2);
    assert!(app.pending_removal.is_none());
}

#[test]
fn connected_export_links_to_filters_without_any_measurements() {
    let mut app = App::offline(None, false);
    app.native_endpoint = Some(("127.0.0.1:11000".into(), 5000));
    let out = screen(&mut app, 3);
    assert!(shows(&out, "Manage Dirac filters…"));
    assert!(!shows(&out, "Remove filter"));
}

#[test]
fn export_edits_player_name_and_resets_consent_without_renaming_session() {
    let ctx = egui::Context::default();
    design::configure(&ctx);
    let mut app = App::offline(None, true);
    app.tab = 3;
    let room = app.session.name.clone();
    let size = Vec2::new(1150., 1400.);
    frame(&mut app, &ctx, size, vec![]);
    let out = frame(&mut app, &ctx, size, vec![]);
    assert!(shows(&out, "Filter name"));
    let input = text_centre(&out, "OpenWave — Stereo");
    click(&mut app, &ctx, size, input);
    app.transfer_ack = true;
    frame(
        &mut app,
        &ctx,
        size,
        vec![egui::Event::Text("Evening · Flat".into())],
    );
    assert_eq!(app.session.filter_name(), "Evening · Flat");
    assert!(!app.transfer_ack);
    let out = frame(&mut app, &ctx, size, vec![]);
    click(&mut app, &ctx, size, text_centre(&out, "Level priority"));
    assert_eq!(app.session.filter_name(), "Evening · Flat");
    assert_eq!(app.session.name, room);
    app.session.native_filter_name = "a".repeat(81);
    assert!(shows(
        &screen(&mut app, 3),
        "Shorten the filter name to 80 UTF-8 bytes or fewer."
    ));
}
