// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Thomas Volk

//! Encodes a project (as returned by the daemon's `project` query) into a Standard MIDI File.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Format {
    /// Single merged track.
    Type0,
    /// Conductor track followed by one track per project track.
    Type1,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ExportError(pub String);

const PPQN: u16 = 480;

/// Why [`export_current`] failed.
pub(crate) enum ExportFailure {
    Client(crate::client::ClientError),
    NoCurrentProject,
    Encode(ExportError),
    /// `ErrorKind::AlreadyExists` means the target exists and `force` was not set.
    Write(std::io::Error),
}

/// Fetches the daemon's current project and writes it to `path` as one loop of SMF.
pub(crate) fn export_current(
    sock_path: &std::path::Path,
    path: &std::path::Path,
    format: Format,
    force: bool,
) -> Result<(), ExportFailure> {
    let response =
        crate::client::send_command(sock_path, serde_json::json!({"command": "project"}))
            .map_err(ExportFailure::Client)?;
    let current = response
        .get("current")
        .ok_or(ExportFailure::NoCurrentProject)?;
    let bytes = encode(current, format).map_err(ExportFailure::Encode)?;
    write_file(path, &bytes, force).map_err(ExportFailure::Write)
}

/// Writes `bytes` to `path`. Without `force`, fails with `AlreadyExists` if the file exists.
fn write_file(path: &std::path::Path, bytes: &[u8], force: bool) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    if force {
        opts.create(true).truncate(true);
    } else {
        opts.create_new(true);
    }
    opts.open(path)?.write_all(bytes)
}

/// Encodes one loop of `project` (the daemon's project JSON) as a Standard MIDI File.
pub(crate) fn encode(project: &Value, format: Format) -> Result<Vec<u8>, ExportError> {
    let header = &project["header"];
    let bpm = header["bpm"]
        .as_u64()
        .filter(|b| *b > 0)
        .ok_or_else(|| ExportError("missing or invalid header.bpm".into()))?;
    let loop_duration = header["loop_duration"]
        .as_u64()
        .ok_or_else(|| ExportError("missing header.loop_duration".into()))?;

    let us_per_qn = (60_000_000 / bpm) as u32;
    let tempo = vec![
        0xFF,
        0x51,
        0x03,
        (us_per_qn >> 16) as u8,
        (us_per_qn >> 8) as u8,
        us_per_qn as u8,
    ];

    let mut event_lists = vec![vec![(0, tempo)]];
    for track in project["tracks"].as_array().into_iter().flatten() {
        event_lists.push(track_events(track, loop_duration)?);
    }

    let tracks: Vec<Vec<u8>> = match format {
        Format::Type1 => event_lists
            .into_iter()
            .map(|events| encode_track(events, loop_duration))
            .collect(),
        Format::Type0 => {
            let mut merged: Vec<_> = event_lists.into_iter().flatten().collect();
            merged.sort_by_key(|(tick, data)| (*tick, same_tick_rank(data[0])));
            vec![encode_track(merged, loop_duration)]
        }
    };
    let format_word: u16 = match format {
        Format::Type0 => 0,
        Format::Type1 => 1,
    };

    let mut out = Vec::new();
    out.extend_from_slice(b"MThd");
    out.extend_from_slice(&6u32.to_be_bytes());
    out.extend_from_slice(&format_word.to_be_bytes());
    out.extend_from_slice(&(tracks.len() as u16).to_be_bytes());
    out.extend_from_slice(&PPQN.to_be_bytes());
    for t in tracks {
        out.extend_from_slice(b"MTrk");
        out.extend_from_slice(&(t.len() as u32).to_be_bytes());
        out.extend_from_slice(&t);
    }
    Ok(out)
}

fn field_u64(v: &Value, key: &str) -> Result<u64, ExportError> {
    v[key]
        .as_u64()
        .ok_or_else(|| ExportError(format!("missing or invalid track field {key:?}")))
}

fn index_u64(v: &Value, i: usize) -> Result<u64, ExportError> {
    v[i].as_u64()
        .ok_or_else(|| ExportError(format!("invalid event entry {v}")))
}

/// Builds the absolute-tick events of one project track, sorted by tick.
fn track_events(track: &Value, loop_duration: u64) -> Result<Vec<(u64, Vec<u8>)>, ExportError> {
    let channel = field_u64(track, "channel")?;
    if !(1..=16).contains(&channel) {
        return Err(ExportError(format!("invalid channel {channel}")));
    }
    let ch = (channel - 1) as u8;
    let mut events = Vec::new();

    let name = track["name"].as_str().unwrap_or("");
    let mut meta = vec![0xFF, 0x03];
    write_vlq(&mut meta, name.len() as u64);
    meta.extend_from_slice(name.as_bytes());
    events.push((0, meta));

    events.push((0, vec![0xC0 | ch, field_u64(track, "instrument")? as u8]));

    for note in track["notes"].as_array().into_iter().flatten() {
        let start = index_u64(note, 0)?;
        let duration = index_u64(note, 1)?;
        let pitch = index_u64(note, 2)? as u8;
        let velocity = index_u64(note, 3)? as u8;
        events.push((start, vec![0x90 | ch, pitch, velocity]));
        events.push((
            (start + duration).min(loop_duration),
            vec![0x80 | ch, pitch, 0],
        ));
    }

    for bend in track["pitch-bends"].as_array().into_iter().flatten() {
        let tick = index_u64(bend, 0)?;
        let value = index_u64(bend, 1)?.min(16383);
        events.push((
            tick,
            vec![0xE0 | ch, (value & 0x7F) as u8, (value >> 7) as u8],
        ));
    }

    events.sort_by_key(|(tick, data)| (*tick, same_tick_rank(data[0])));
    Ok(events)
}

/// Order of events sharing a tick: meta, program change, note-off, then the rest, so a
/// re-struck note is released before it sounds again.
fn same_tick_rank(status: u8) -> u8 {
    match status & 0xF0 {
        0xF0 => 0,
        0xC0 => 1,
        0x80 => 2,
        _ => 3,
    }
}

/// Encodes absolute-tick events (already sorted) into track bytes, ending at `end_tick`.
fn encode_track(events: Vec<(u64, Vec<u8>)>, end_tick: u64) -> Vec<u8> {
    let mut out = Vec::new();
    let mut last = 0u64;
    for (tick, data) in events {
        write_vlq(&mut out, tick - last);
        out.extend_from_slice(&data);
        last = tick;
    }
    write_vlq(&mut out, end_tick.saturating_sub(last));
    out.extend_from_slice(&[0xFF, 0x2F, 0x00]);
    out
}

fn write_vlq(out: &mut Vec<u8>, mut value: u64) {
    let mut buf = [0u8; 10];
    let mut i = buf.len() - 1;
    buf[i] = (value & 0x7F) as u8;
    value >>= 7;
    while value > 0 {
        i -= 1;
        buf[i] = ((value & 0x7F) as u8) | 0x80;
        value >>= 7;
    }
    out.extend_from_slice(&buf[i..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Splits an SMF into the bodies of its chunks (MThd first, then each MTrk).
    fn chunk_bodies(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            let len = u32::from_be_bytes(bytes[i + 4..i + 8].try_into().unwrap()) as usize;
            out.push(bytes[i + 8..i + 8 + len].to_vec());
            i += 8 + len;
        }
        out
    }

    #[test]
    fn note_overhanging_loop_end_is_truncated_at_loop_duration() {
        let project = json!({
            "header": {"bpm": 120, "loop_duration": 1920},
            "tracks": [{
                "name": "", "channel": 1, "instrument": 0,
                "notes": [[1440, 960, 64, 90]], "pitch-bends": []
            }]
        });

        let bytes = encode(&project, Format::Type1).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            0x00, 0xFF, 0x03, 0x00,
            0x00, 0xC0, 0x00,
            0x8B, 0x20, 0x90, 64, 90, // note on at 1440
            0x83, 0x60, 0x80, 64, 0,  // note off forced to 1920
            0x00, 0xFF, 0x2F, 0x00,
        ];
        assert_eq!(chunk_bodies(&bytes)[2], expected);
    }

    #[test]
    fn pitch_bends_are_written_as_14_bit_lsb_first_events() {
        let project = json!({
            "header": {"bpm": 120, "loop_duration": 960},
            "tracks": [{
                "name": "", "channel": 3, "instrument": 0,
                "notes": [], "pitch-bends": [[240, 8192], [480, 16383]]
            }]
        });

        let bytes = encode(&project, Format::Type1).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            0x00, 0xFF, 0x03, 0x00,
            0x00, 0xC2, 0x00,
            0x81, 0x70, 0xE2, 0x00, 0x40, // tick 240: centre (8192)
            0x81, 0x70, 0xE2, 0x7F, 0x7F, // tick 480: max (16383)
            0x83, 0x60, 0xFF, 0x2F, 0x00, // end at 960
        ];
        assert_eq!(chunk_bodies(&bytes)[2], expected);
    }

    #[test]
    fn note_off_precedes_note_on_at_the_same_tick_regardless_of_input_order() {
        let project = json!({
            "header": {"bpm": 120, "loop_duration": 960},
            "tracks": [{
                "name": "", "channel": 1, "instrument": 0,
                "notes": [[480, 480, 60, 80], [0, 480, 60, 80]], "pitch-bends": []
            }]
        });

        let bytes = encode(&project, Format::Type1).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            0x00, 0xFF, 0x03, 0x00,
            0x00, 0xC0, 0x00,
            0x00, 0x90, 60, 80,
            0x83, 0x60, 0x80, 60, 0, // off of first note at 480 ...
            0x00, 0x90, 60, 80,       // ... before the second note on
            0x83, 0x60, 0x80, 60, 0,
            0x00, 0xFF, 0x2F, 0x00,
        ];
        assert_eq!(chunk_bodies(&bytes)[2], expected);
    }

    #[test]
    fn type0_merges_tempo_and_all_tracks_into_a_single_track() {
        let project = json!({
            "header": {"bpm": 120, "loop_duration": 960},
            "tracks": [
                {"name": "a", "channel": 1, "instrument": 0,
                 "notes": [[0, 480, 60, 80]], "pitch-bends": []},
                {"name": "b", "channel": 2, "instrument": 0,
                 "notes": [[0, 480, 64, 80]], "pitch-bends": []}
            ]
        });

        let bytes = encode(&project, Format::Type0).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 0, 0, 1, 0x01, 0xE0,
            b'M', b'T', b'r', b'k', 0, 0, 0, 45,
            0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20,
            0x00, 0xFF, 0x03, 0x01, b'a',
            0x00, 0xFF, 0x03, 0x01, b'b',
            0x00, 0xC0, 0x00,
            0x00, 0xC1, 0x00,
            0x00, 0x90, 60, 80,
            0x00, 0x91, 64, 80,
            0x83, 0x60, 0x80, 60, 0,
            0x00, 0x81, 64, 0,
            0x83, 0x60, 0xFF, 0x2F, 0x00,
        ];
        assert_eq!(bytes, expected);
    }

    #[test]
    fn empty_project_type1_has_only_conductor_track_with_tempo_and_end_at_loop_end() {
        let project = json!({"header": {"bpm": 120, "loop_duration": 1920}, "tracks": []});

        let bytes = encode(&project, Format::Type1).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 1, 0, 1, 0x01, 0xE0,
            b'M', b'T', b'r', b'k', 0, 0, 0, 12,
            0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20, // tempo 500000 us/qn = 120 bpm
            0x8F, 0x00, 0xFF, 0x2F, 0x00,             // delta 1920, end of track
        ];
        assert_eq!(bytes, expected);
    }

    #[test]
    fn type1_project_track_gets_name_program_change_and_notes_on_its_channel() {
        let project = json!({
            "header": {"bpm": 120, "loop_duration": 1920},
            "tracks": [{
                "name": "lead", "channel": 2, "instrument": 5,
                "notes": [[0, 480, 60, 100]], "pitch-bends": []
            }]
        });

        let bytes = encode(&project, Format::Type1).unwrap();

        #[rustfmt::skip]
        let expected: Vec<u8> = vec![
            b'M', b'T', b'h', b'd', 0, 0, 0, 6, 0, 1, 0, 2, 0x01, 0xE0,
            b'M', b'T', b'r', b'k', 0, 0, 0, 12,
            0x00, 0xFF, 0x51, 0x03, 0x07, 0xA1, 0x20,
            0x8F, 0x00, 0xFF, 0x2F, 0x00,
            b'M', b'T', b'r', b'k', 0, 0, 0, 25,
            0x00, 0xFF, 0x03, 0x04, b'l', b'e', b'a', b'd', // track name
            0x00, 0xC1, 0x05,                               // program change ch2 -> 5
            0x00, 0x91, 60, 100,                            // note on
            0x83, 0x60, 0x81, 60, 0,                        // delta 480, note off
            0x8B, 0x20, 0xFF, 0x2F, 0x00,                   // delta 1440, end of track
        ];
        assert_eq!(bytes, expected);
    }
}
