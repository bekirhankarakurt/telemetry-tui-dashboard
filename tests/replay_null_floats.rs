//! Records samples with non-finite floats, replays them and draws the result.

use std::fs;
use std::sync::mpsc;

use ratatui::backend::TestBackend;
use ratatui::Terminal;
use telemetry_tui_dashboard::alerts::Thresholds;
use telemetry_tui_dashboard::app::{App, LayoutMode};
use telemetry_tui_dashboard::net::Msg;
use telemetry_tui_dashboard::packet::{Packet, Telemetry};
use telemetry_tui_dashboard::record::{spawn_replay, Record, Recorder};
use telemetry_tui_dashboard::ui;

/// Record one sample per CPU value, replay the file and return the messages.
fn replay(name: &str, cpu: &[f32]) -> Vec<Msg> {
    let file = format!("tld-null-{name}-{}.jsonl", std::process::id());
    let path = std::env::temp_dir().join(file);
    let _ = fs::remove_file(&path);
    let mut recorder = Recorder::create(&path).unwrap();
    for (seq, &cpu_percent) in (1u32..).zip(cpu) {
        let packet = Packet {
            seq: Some(seq),
            timestamp_ns: 0,
            telemetry: Telemetry {
                cpu_percent,
                load1: cpu_percent,
                ..Telemetry::default()
            },
        };
        recorder.write(&Record::new(0.0, "a", &packet)).unwrap();
    }
    let (tx, rx) = mpsc::channel();
    spawn_replay(&path, 1.0, tx).unwrap().join().unwrap();
    let _ = fs::remove_file(&path);
    rx.try_iter().collect()
}

fn draw(app: &App) -> String {
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    terminal.draw(|f| ui::draw(f, app)).unwrap();
    let buffer = terminal.backend().buffer();
    buffer.content().iter().map(|cell| cell.symbol()).collect()
}

fn app_after(msgs: Vec<Msg>, layout: LayoutMode) -> App {
    let mut app = App::new("test".into(), 16, layout, Thresholds::default());
    for msg in msgs {
        app.handle_msg(msg);
    }
    app
}

#[test]
fn replay_keeps_samples_with_non_finite_floats() {
    let cpu = [10.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 30.0];
    for layout in [LayoutMode::Tabs, LayoutMode::SideBySide] {
        let app = app_after(replay(&format!("mixed-{layout:?}"), &cpu), layout);
        assert_eq!(app.status, "replay finished: 5 packets, 0 unreadable lines");
        let source = &app.sources[0];
        assert_eq!((source.seq.received, source.seq.lost), (5, 0));
        assert_eq!(source.cpu.len(), 5);
        let screen = draw(&app);
        assert!(screen.contains("CPU min 10% avg 20% max 30%"), "{screen}");
    }
}

#[test]
fn only_non_finite_floats_draw_without_statistics_or_alerts() {
    for layout in [LayoutMode::Tabs, LayoutMode::SideBySide] {
        let msgs = replay(&format!("only-{layout:?}"), &[f32::NAN, f32::INFINITY]);
        let app = app_after(msgs, layout);
        assert_eq!(app.sources[0].cpu.summary(), None);
        let screen = draw(&app);
        assert!(!screen.contains("CPU min"), "{screen}");
        assert!(screen.contains("alerts: none"), "{screen}");
    }
}
