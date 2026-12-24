//! Runs the binary with no terminal attached and checks the CSV export.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use telemetry_tui_dashboard::export::CSV_HEADER;
use telemetry_tui_dashboard::packet::{Packet, Telemetry};
use telemetry_tui_dashboard::record::{Record, Recorder};

/// A fresh directory holding a two-sample recording, removed on drop.
struct Session {
    dir: PathBuf,
    recording: PathBuf,
}

impl Session {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("tld-export-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let recording = dir.join("session.jsonl");
        let mut recorder = Recorder::create(&recording).unwrap();
        for seq in 1..=2 {
            let packet = Packet {
                seq: Some(seq),
                timestamp_ns: 0,
                telemetry: Telemetry::default(),
            };
            recorder
                .write(&Record::new(f64::from(seq), "10.0.0.7:41000", &packet))
                .unwrap();
        }
        Self { dir, recording }
    }

    fn cut_last_line(&self) {
        let text = fs::read_to_string(&self.recording).unwrap();
        fs::write(&self.recording, &text[..text.len() - 10]).unwrap();
    }

    fn export(&self, output: Option<&PathBuf>) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_telemetry-tui-dashboard"));
        cmd.arg("--export-csv").arg(&self.recording);
        if let Some(path) = output {
            cmd.arg("--output").arg(path);
        }
        cmd.stdin(Stdio::null()).output().unwrap()
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn expected() -> String {
    let zeros = ",0".repeat(14);
    format!("{CSV_HEADER}\n1,10.0.0.7:41000,1{zeros}\n2,10.0.0.7:41000,2{zeros}\n")
}

#[test]
fn writes_csv_to_stdout() {
    let s = Session::new("stdout");
    let out = s.export(None);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(String::from_utf8(out.stdout).unwrap(), expected());
    assert!(String::from_utf8_lossy(&out.stderr).contains("exported 2 samples"));
}

#[test]
fn writes_csv_to_a_new_file_only() {
    let s = Session::new("file");
    let csv = s.dir.join("session.csv");
    let out = s.export(Some(&csv));
    assert!(out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty());
    assert_eq!(fs::read_to_string(&csv).unwrap(), expected());

    fs::write(&csv, "keep").unwrap();
    let out = s.export(Some(&csv));
    assert!(!out.status.success());
    assert_eq!(fs::read_to_string(&csv).unwrap(), "keep");
}

#[test]
fn truncated_recording_fails_and_leaves_no_file() {
    let s = Session::new("truncated");
    s.cut_last_line();
    let csv = s.dir.join("session.csv");
    let out = s.export(Some(&csv));
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("line 2: recording is truncated"), "{err}");
    assert!(!csv.exists());
}

#[test]
fn missing_recording_fails() {
    let s = Session::new("missing");
    fs::remove_file(&s.recording).unwrap();
    let csv = s.dir.join("session.csv");
    let out = s.export(Some(&csv));
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot open recording"));
    assert!(!csv.exists());
}
