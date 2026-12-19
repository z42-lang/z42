use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Duration;

use super::{
    escape_field, finish_graceful_wire_exit, parse_u32_csv, read_commands, unescape_field,
    valid_relative,
};

#[test]
fn escape_and_unescape_round_trip() {
    let samples = [
        "",
        "plain text",
        "tab\there\nnewline\rcr\\slash",
        "中文 界 \\t \\n",
    ];
    for s in samples {
        let enc = escape_field(s);
        assert!(!enc.contains(['\t', '\n', '\r']), "encoded must stay single-line/field: {enc:?}");
        assert_eq!(unescape_field(&enc).unwrap(), s);
    }
    assert!(unescape_field("bad\\").is_err());
    assert!(unescape_field("bad\\x").is_err());
}

#[test]
fn parse_u32_csv_validates_lines() {
    assert_eq!(parse_u32_csv("").unwrap(), Vec::<u32>::new());
    assert_eq!(parse_u32_csv("5").unwrap(), vec![5]);
    assert_eq!(parse_u32_csv("5,12,100").unwrap(), vec![5, 12, 100]);
    assert!(parse_u32_csv("0").is_err());
    assert!(parse_u32_csv("abc").is_err());
}

#[test]
fn valid_relative_rejects_traversal() {
    assert!(valid_relative("src/Main.z42"));
    assert!(!valid_relative(""));
    assert!(!valid_relative("../Main.z42"));
    assert!(!valid_relative("/abs/Main.z42"));
}

#[test]
fn finish_graceful_wire_exit_preserves_unread_exit_when_adapter_delays_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let adapter = std::thread::spawn(move || {
        let (peer, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(peer);
        let mut ok_line = String::new();
        reader.read_line(&mut ok_line).unwrap();
        assert_eq!(ok_line, "OK\n");

        // Simulate LocalSession pausing ReadWire on `_responseSent.Recv()` while writing
        // the DAP continue response to stdout.
        std::thread::sleep(Duration::from_millis(50));

        let mut exit_line = String::new();
        reader.read_line(&mut exit_line).unwrap();
        assert_eq!(exit_line, "EXIT\t0\t\n");
        drop(reader);
    });

    let mut writer = TcpStream::connect(addr).unwrap();
    writer.set_nodelay(true).unwrap();
    let reader_stream = writer.try_clone().unwrap();
    let (tx, rx) = mpsc::sync_channel(16);
    let reader_handle = std::thread::spawn(move || {
        read_commands(BufReader::new(reader_stream), &tx);
    });

    writeln!(writer, "OK").unwrap();
    writeln!(writer, "EXIT\t0\t").unwrap();
    writer.flush().unwrap();
    finish_graceful_wire_exit(&writer, &rx, reader_handle);
    drop(writer);

    adapter.join().unwrap();
}
