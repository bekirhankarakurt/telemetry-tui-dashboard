//! JSONL recording and replay.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;
use std::sync::mpsc::Sender;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::net::Msg;
use crate::packet::{Packet, Telemetry};

/// One line of a recording.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Seconds since the recording session started.
    pub t: f64,
    pub src: String,
    pub seq: Option<u32>,
    pub ts_ns: u64,
    pub data: Telemetry,
}

impl Record {
    pub fn new(t: f64, src: &str, packet: &Packet) -> Self {
        Self {
            t,
            src: src.to_string(),
            seq: packet.seq,
            ts_ns: packet.timestamp_ns,
            data: packet.telemetry,
        }
    }

    pub fn packet(&self) -> Packet {
        Packet {
            seq: self.seq,
            timestamp_ns: self.ts_ns,
            telemetry: self.data,
        }
    }
}

/// Parse one JSONL line, for replay and export alike.
///
/// JSON has no NaN or infinity, so the recorder stores such floats as null.
/// They are read back as NaN. A null in any other telemetry field is an error.
pub fn parse_line(line: impl AsRef<[u8]>) -> Result<Record, serde_json::Error> {
    let mut value: Value = serde_json::from_slice(line.as_ref())?;
    let mut take_null = |key: &str| {
        let data = value.get_mut("data").and_then(Value::as_object_mut);
        data.is_some_and(|d| d.get(key).is_some_and(Value::is_null) && d.remove(key).is_some())
    };
    let cpu = take_null("cpu_percent");
    let load1 = take_null("load1");
    let load5 = take_null("load5");
    let load15 = take_null("load15");
    let mut record: Record = serde_json::from_value(value)?;
    let data = &mut record.data;
    for (was_null, field) in [
        (cpu, &mut data.cpu_percent),
        (load1, &mut data.load1),
        (load5, &mut data.load5),
        (load15, &mut data.load15),
    ] {
        if was_null {
            *field = f32::NAN;
        }
    }
    Ok(record)
}

/// Appends records to a JSONL file.
pub struct Recorder {
    out: BufWriter<File>,
    pub count: u64,
}

impl Recorder {
    /// Open `path` for appending, creating it when needed.
    pub fn create(path: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot open record file {}", path.display()))?;
        Ok(Self {
            out: BufWriter::new(file),
            count: 0,
        })
    }

    pub fn write(&mut self, record: &Record) -> Result<()> {
        serde_json::to_writer(&mut self.out, record)?;
        self.out.write_all(b"\n")?;
        self.out.flush()?;
        self.count += 1;
        Ok(())
    }
}

/// Replay a recording on a background thread, honouring recorded timing.
/// Gaps are divided by `speed` and capped at two seconds.
pub fn spawn_replay(path: &Path, speed: f64, tx: Sender<Msg>) -> Result<JoinHandle<()>> {
    let file =
        File::open(path).with_context(|| format!("cannot open replay file {}", path.display()))?;
    Ok(thread::spawn(move || {
        let mut prev_t: Option<f64> = None;
        let mut sent = 0u64;
        let mut bad = 0u64;
        for line in BufReader::new(file).lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(rec) = parse_line(line) else {
                bad += 1;
                continue;
            };
            if let Some(prev) = prev_t {
                let gap = (rec.t - prev) / speed;
                if gap.is_finite() && gap > 0.0 {
                    thread::sleep(Duration::from_secs_f64(gap.min(2.0)));
                }
            }
            prev_t = Some(rec.t);
            let msg = Msg::Packet {
                src: rec.src.clone(),
                packet: rec.packet(),
            };
            if tx.send(msg).is_err() {
                return;
            }
            sent += 1;
        }
        let _ = tx.send(Msg::Status(format!(
            "replay finished: {sent} packets, {bad} unreadable lines"
        )));
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet() -> Packet {
        Packet {
            seq: Some(4),
            timestamp_ns: 77,
            telemetry: Telemetry {
                cpu_percent: 33.5,
                mem_total_kb: 1024,
                rx_bytes: 99,
                ..Telemetry::default()
            },
        }
    }

    #[test]
    fn record_round_trip() {
        let rec = Record::new(1.5, "10.0.0.1:9", &packet());
        let line = serde_json::to_string(&rec).unwrap();
        assert!(!line.contains('\n'));
        let back = parse_line(&line).unwrap();
        assert_eq!(back, rec);
        assert_eq!(back.packet(), packet());
    }

    #[test]
    fn rejects_garbage_lines() {
        assert!(parse_line("not json").is_err());
        assert!(parse_line("{\"t\": 1.0}").is_err());
    }

    #[test]
    fn non_finite_floats_are_read_back_as_nan() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut p = packet();
            p.telemetry.cpu_percent = bad;
            p.telemetry.load5 = bad;
            let line = serde_json::to_string(&Record::new(0.0, "a", &p)).unwrap();
            assert!(line.contains("\"cpu_percent\":null"));
            let data = parse_line(&line).unwrap().data;
            assert!(data.cpu_percent.is_nan() && data.load5.is_nan());
            assert_eq!((data.load1, data.load15, data.rx_bytes), (0.0, 0.0, 99));
        }
    }

    #[test]
    fn null_is_rejected_outside_float_fields() {
        let line = serde_json::to_string(&Record::new(0.0, "a", &packet())).unwrap();
        for (from, to) in [
            ("\"rx_bytes\":99", "\"rx_bytes\":null"),
            ("\"t\":0.0", "\"t\":null"),
            ("\"ts_ns\":77", "\"ts_ns\":null"),
            ("\"src\":\"a\"", "\"src\":null"),
        ] {
            assert!(line.contains(from), "{from} not in {line}");
            assert!(parse_line(line.replace(from, to)).is_err(), "{to}");
        }
        assert!(parse_line("{\"t\":0,\"src\":\"a\",\"ts_ns\":0,\"data\":null}").is_err());
        assert!(parse_line("null").is_err());
    }

    #[test]
    fn recorder_writes_one_line_per_record() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("tld-test-{}.jsonl", std::process::id()));
        let _ = std::fs::remove_file(&path);
        {
            let mut r = Recorder::create(&path).unwrap();
            r.write(&Record::new(0.0, "a", &packet())).unwrap();
            r.write(&Record::new(1.0, "a", &packet())).unwrap();
            assert_eq!(r.count, 2);
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        let records: Vec<Record> = text.lines().map(|l| parse_line(l).unwrap()).collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[1].t, 1.0);
    }

    #[test]
    fn replay_sends_packets_then_status() {
        let dir = std::env::temp_dir();
        let path = dir.join(format!("tld-replay-{}.jsonl", std::process::id()));
        let lines = [
            serde_json::to_string(&Record::new(0.0, "a", &packet())).unwrap(),
            "garbage".to_string(),
            serde_json::to_string(&Record::new(0.0, "b", &packet())).unwrap(),
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let handle = spawn_replay(&path, 1.0, tx).unwrap();
        handle.join().unwrap();
        let _ = std::fs::remove_file(&path);
        let msgs: Vec<Msg> = rx.try_iter().collect();
        assert_eq!(msgs.len(), 3);
        assert!(matches!(&msgs[0], Msg::Packet { src, .. } if src == "a"));
        assert!(matches!(&msgs[1], Msg::Packet { src, .. } if src == "b"));
        assert!(matches!(&msgs[2], Msg::Status(s) if s.contains("1 unreadable")));
    }
}
