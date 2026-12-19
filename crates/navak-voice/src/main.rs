//! The engine's on-demand, local dictation child.

mod device;
mod service;

use std::io::{self, BufRead, Read, Write};
use std::process::ExitCode;
use std::sync::mpsc::{SyncSender, sync_channel};

use navak_voice::wire::{ErrorCode, MAX_FRAME_BYTES, Reply, Request, VERSION};

enum Message {
    Command(Request),
    Invalid,
}

fn read_command(reader: &mut impl BufRead) -> io::Result<Option<Message>> {
    let mut line = Vec::new();
    let bytes = reader
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_until(b'\n', &mut line)?;
    if bytes == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') || !line.trim_ascii_start().starts_with(b"{") {
        return Ok(Some(Message::Invalid));
    }
    Ok(Some(match serde_json::from_slice(&line) {
        Ok(request) => Message::Command(request),
        Err(_) => Message::Invalid,
    }))
}

fn read_commands(mut reader: impl BufRead, tx: SyncSender<Message>) {
    while let Ok(Some(message)) = read_command(&mut reader) {
        let invalid = matches!(message, Message::Invalid);
        if tx.send(message).is_err() || invalid {
            break;
        }
    }
}

fn send_reply(out: &mut impl Write, reply: &Reply) -> io::Result<()> {
    let too_large = Reply::Error {
        code: ErrorCode::ResultTooLarge,
    };
    let reply = match reply {
        Reply::Finished { text } if text.len() > MAX_FRAME_BYTES => &too_large,
        other => other,
    };
    let mut frame = serde_json::to_vec(reply)?;
    if frame.len() > MAX_FRAME_BYTES {
        frame = serde_json::to_vec(&too_large)?;
    }
    frame.push(b'\n');
    out.write_all(&frame)?;
    out.flush()
}

fn run(settings: device::Settings) -> io::Result<()> {
    let mut out = io::stdout().lock();
    send_reply(&mut out, &Reply::Ready { version: VERSION })?;
    let (tx, rx) = sync_channel(0);
    // A partial frame must never prevent microphone closure or idle exit.
    std::thread::Builder::new()
        .name("voice-commands".into())
        .spawn(move || read_commands(io::stdin().lock(), tx))?;
    let factory = move || device::open(&settings);
    service::serve(
        service::Service::new(factory, std::time::Instant::now),
        &rx,
        &mut out,
    )
}

fn main() -> ExitCode {
    let Some(settings) = device::Settings::parse(std::env::args_os().skip(1)) else {
        return ExitCode::FAILURE;
    };
    match run(settings) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_and_oversized_frames_fail_closed() {
        for input in [
            br#"{"op":"start"}"#.to_vec(),
            b"[\"start\"]\n".to_vec(),
            vec![b' '; MAX_FRAME_BYTES + 10],
        ] {
            let mut input = input.as_slice();
            assert!(matches!(
                read_command(&mut input).unwrap(),
                Some(Message::Invalid)
            ));
        }
        let mut input = br#"{"op":"cancel"}"#.to_vec();
        input.resize(MAX_FRAME_BYTES, b' ');
        input.push(b'\n');
        assert!(matches!(
            read_command(&mut input.as_slice()).unwrap(),
            Some(Message::Command(_))
        ));
    }

    #[test]
    fn json_escaping_cannot_exceed_the_output_limit_or_split_a_result() {
        let mut out = Vec::new();
        send_reply(
            &mut out,
            &Reply::Finished {
                text: "\n".repeat(MAX_FRAME_BYTES),
            },
        )
        .unwrap();
        assert_eq!(out, b"{\"type\":\"error\",\"code\":\"result_too_large\"}\n");
        out.clear();
        send_reply(
            &mut out,
            &Reply::Finished {
                text: "one\ntwo".into(),
            },
        )
        .unwrap();
        assert_eq!(out, b"{\"type\":\"finished\",\"text\":\"one\\ntwo\"}\n");
    }
}
