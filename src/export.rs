//! CSV export of JSONL recordings.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;
use thiserror::Error;

use crate::record::Record;

/// Header row. Column names and order are part of the public interface.
pub const CSV_HEADER: &str = "t,src,seq,ts_ns,cpu_percent,mem_total_kb,mem_avail_kb,\
swap_total_kb,swap_free_kb,uptime_s,load1,load5,load15,rx_bytes,tx_bytes,rx_packets,tx_packets";

/// Longest accepted recording line, including the newline.
pub const MAX_LINE_LEN: usize = 64 * 1024;

/// Reasons an export stops. Line numbers start at 1.
#[derive(Debug, Error)]
pub enum ExportError {
    #[error("line {line}: cannot read recording")]
    Read { line: u64, source: io::Error },
    #[error("line {line}: recording is truncated, the last sample is incomplete")]
    Truncated { line: u64 },
    #[error("line {line}: longer than {max} bytes, not a recording", max = MAX_LINE_LEN)]
    LineTooLong { line: u64 },
    #[error("line {line}: corrupt recording: {reason}")]
    Corrupt { line: u64, reason: String },
    #[error("cannot write CSV")]
    Write(#[from] io::Error),
}

/// Convert a recording to CSV and return the number of samples written.
/// Blank lines are skipped, as in replay. Any other unreadable line is an error.
pub fn export<R: BufRead, W: Write>(mut input: R, mut out: W) -> Result<u64, ExportError> {
    writeln!(out, "{CSV_HEADER}")?;
    let mut buf = Vec::new();
    let mut line = 0u64;
    let mut samples = 0u64;
    loop {
        line += 1;
        buf.clear();
        let n = input
            .by_ref()
            .take(MAX_LINE_LEN as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|source| ExportError::Read { line, source })?;
        if n == 0 {
            break;
        }
        if n > MAX_LINE_LEN {
            return Err(ExportError::LineTooLong { line });
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        write_row(&mut out, &parse(&buf, line)?)?;
        samples += 1;
    }
    out.flush()?;
    Ok(samples)
}

/// Export `input` to the new file `output`. An existing file is never
/// overwritten, and an incomplete output file is removed on error.
pub fn export_to_file(input: &Path, output: &Path) -> Result<u64> {
    let reader = open(input)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .with_context(|| format!("cannot create output file {}", output.display()))?;
    let result = export(reader, BufWriter::new(file));
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result.with_context(|| format!("cannot export {}", input.display()))
}

/// Export `input` to standard output. A reader that closes the pipe early,
/// such as `head`, is not an error; the result is then `None`.
pub fn export_to_stdout(input: &Path) -> Result<Option<u64>> {
    let reader = open(input)?;
    match export(reader, BufWriter::new(io::stdout().lock())) {
        Ok(samples) => Ok(Some(samples)),
        Err(ExportError::Write(e)) if e.kind() == io::ErrorKind::BrokenPipe => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot export {}", input.display())),
    }
}

fn open(path: &Path) -> Result<BufReader<File>> {
    let file =
        File::open(path).with_context(|| format!("cannot open recording {}", path.display()))?;
    Ok(BufReader::new(file))
}

fn parse(bytes: &[u8], line: u64) -> Result<Record, ExportError> {
    let mut value: Value = serde_json::from_slice(bytes).map_err(|e| {
        if e.is_eof() && !bytes.ends_with(b"\n") {
            ExportError::Truncated { line }
        } else {
            ExportError::Corrupt {
                line,
                reason: format!("invalid JSON at column {}", e.column()),
            }
        }
    })?;
    // JSON has no NaN or infinity, so the recorder stores such floats as null.
    let mut take_null = |key: &str| {
        let data = value.get_mut("data").and_then(Value::as_object_mut);
        data.is_some_and(|d| d.get(key).is_some_and(Value::is_null) && d.remove(key).is_some())
    };
    let cpu = take_null("cpu_percent");
    let load1 = take_null("load1");
    let load5 = take_null("load5");
    let load15 = take_null("load15");
    let mut record: Record = serde_json::from_value(value).map_err(|e| ExportError::Corrupt {
        line,
        reason: e.to_string(),
    })?;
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

fn write_row<W: Write>(out: &mut W, r: &Record) -> io::Result<()> {
    let d = &r.data;
    let fields = [
        r.t.to_string(),
        quote(&r.src),
        r.seq.map(|s| s.to_string()).unwrap_or_default(),
        r.ts_ns.to_string(),
        float(d.cpu_percent),
        d.mem_total_kb.to_string(),
        d.mem_avail_kb.to_string(),
        d.swap_total_kb.to_string(),
        d.swap_free_kb.to_string(),
        d.uptime_s.to_string(),
        float(d.load1),
        float(d.load5),
        float(d.load15),
        d.rx_bytes.to_string(),
        d.tx_bytes.to_string(),
        d.rx_packets.to_string(),
        d.tx_packets.to_string(),
    ];
    writeln!(out, "{}", fields.join(","))
}

/// Format a float, leaving the field empty when it is not finite.
fn float(v: f32) -> String {
    if v.is_finite() {
        v.to_string()
    } else {
        String::new()
    }
}

/// Quote a text field when it contains a CSV special character.
fn quote(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::packet::{Packet, Telemetry};

    fn record(src: &str, seq: Option<u32>) -> Record {
        let packet = Packet {
            seq,
            timestamp_ns: 1_700_000_000_000_000_001,
            telemetry: Telemetry {
                cpu_percent: 12.5,
                mem_total_kb: 1,
                mem_avail_kb: 2,
                swap_total_kb: 3,
                swap_free_kb: 4,
                uptime_s: 5,
                load1: 0.1,
                load5: 0.2,
                load15: 0.3,
                rx_bytes: u64::MAX,
                tx_bytes: 7,
                rx_packets: 8,
                tx_packets: 9,
            },
        };
        Record::new(1.25, src, &packet)
    }

    fn json(r: &Record) -> String {
        serde_json::to_string(r).unwrap()
    }

    fn run(input: &[u8]) -> (Result<u64, ExportError>, String) {
        let mut out = Vec::new();
        let result = export(input, &mut out);
        (result, String::from_utf8(out).unwrap())
    }

    #[test]
    fn writes_every_column_in_order() {
        let line = json(&record("10.0.0.7:41000", Some(42)));
        let (result, csv) = run(format!("{line}\n").as_bytes());
        assert_eq!(result.unwrap(), 1);
        assert_eq!(
            csv,
            "t,src,seq,ts_ns,cpu_percent,mem_total_kb,mem_avail_kb,swap_total_kb,swap_free_kb,\
             uptime_s,load1,load5,load15,rx_bytes,tx_bytes,rx_packets,tx_packets\n\
             1.25,10.0.0.7:41000,42,1700000000000000001,12.5,1,2,3,4,5,0.1,0.2,0.3,\
             18446744073709551615,7,8,9\n"
        );
    }

    #[test]
    fn missing_seq_is_an_empty_field() {
        let (result, csv) = run(json(&record("a", None)).as_bytes());
        assert_eq!(result.unwrap(), 1);
        assert!(csv.lines().nth(1).unwrap().starts_with("1.25,a,,17"));
    }

    #[test]
    fn non_finite_floats_are_empty_fields() {
        let mut r = record("a", Some(1));
        r.data.cpu_percent = f32::NAN;
        r.data.load15 = f32::INFINITY;
        let (result, csv) = run(json(&r).as_bytes());
        assert_eq!(result.unwrap(), 1);
        let row: Vec<&str> = csv.lines().nth(1).unwrap().split(',').collect();
        assert_eq!(row.len(), 17);
        assert_eq!((row[4], row[10], row[12]), ("", "0.1", ""));
    }

    #[test]
    fn quotes_special_characters() {
        assert_eq!(quote("[::1]:9000"), "[::1]:9000");
        assert_eq!(quote("a,b"), "\"a,b\"");
        assert_eq!(quote("a\"b\n"), "\"a\"\"b\n\"");
    }

    #[test]
    fn empty_and_blank_input_give_only_the_header() {
        for input in ["", "\n", " \r\n\n"] {
            let (result, csv) = run(input.as_bytes());
            assert_eq!(result.unwrap(), 0);
            assert_eq!(csv, format!("{CSV_HEADER}\n"));
        }
    }

    #[test]
    fn every_cut_of_the_last_line_is_truncated() {
        let line = json(&record("a", Some(1)));
        for cut in 1..line.len() {
            let (result, csv) = run(format!("{line}\n{}", &line[..cut]).as_bytes());
            assert!(
                matches!(result, Err(ExportError::Truncated { line: 2 })),
                "cut at {cut}: {result:?}"
            );
            assert_eq!(csv.lines().count(), 2);
        }
    }

    #[test]
    fn corrupt_lines_are_reported_with_their_number() {
        let good = json(&record("a", Some(1)));
        let half = &good[..good.len() / 2];
        let bad: [&[u8]; 7] = [
            b"garbage",
            b"\xff\xfe",
            b"[]",
            b"{\"t\": 1.0}",
            b"{\"t\":0,\"src\":\"a\",\"seq\":-1,\"ts_ns\":0,\"data\":{}}",
            b"{\"t\":0,\"src\":\"a\",\"seq\":1,\"ts_ns\":0,\"data\":{\"rx_bytes\":null}}",
            half.as_bytes(),
        ];
        for case in bad {
            let input = [good.as_bytes(), b"\n\n", case, b"\n", good.as_bytes()].concat();
            let (result, _) = run(&input);
            assert!(
                matches!(result, Err(ExportError::Corrupt { line: 3, .. })),
                "{case:?}: {result:?}"
            );
        }
    }

    #[test]
    fn overlong_line_is_rejected() {
        let blank = vec![b' '; MAX_LINE_LEN - 1];
        assert_eq!(run(&[&blank[..], b"\n"].concat()).0.unwrap(), 0);
        let (result, _) = run(&[&blank[..], b"  \n"].concat());
        assert!(matches!(result, Err(ExportError::LineTooLong { line: 1 })));
    }
}
