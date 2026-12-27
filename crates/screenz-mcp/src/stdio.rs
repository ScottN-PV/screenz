use std::io::{self, BufRead, Write};

use crate::{
    protocol::{INVALID_REQUEST, PARSE_ERROR, Server, error_json},
    types::ToolBackend,
};

/// Maximum accepted JSON-RPC request line size in bytes (1 MiB).
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

enum ReadLineStatus {
    Eof,
    Line(Vec<u8>),
    TooLong,
}

fn read_bounded_line<R: BufRead>(reader: &mut R, max_bytes: usize) -> io::Result<ReadLineStatus> {
    let mut buf = Vec::new();
    let mut too_long = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            if buf.is_empty() && !too_long {
                return Ok(ReadLineStatus::Eof);
            }
            return Ok(if too_long {
                ReadLineStatus::TooLong
            } else {
                ReadLineStatus::Line(buf)
            });
        }

        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..nl_pos];
            if !too_long {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    too_long = true;
                } else {
                    buf.extend_from_slice(chunk);
                }
            }
            reader.consume(nl_pos + 1);
            return Ok(if too_long {
                ReadLineStatus::TooLong
            } else {
                ReadLineStatus::Line(buf)
            });
        }

        let len = available.len();
        if !too_long {
            if buf.len().saturating_add(len) > max_bytes {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(available);
            }
        }
        reader.consume(len);
    }
}

fn write_response_line<W: Write>(writer: &mut W, json_line: &str) -> io::Result<bool> {
    if let Err(e) = writer.write_all(json_line.as_bytes()) {
        if e.kind() == io::ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(e);
    }
    if let Err(e) = writer.write_all(b"\n") {
        if e.kind() == io::ErrorKind::BrokenPipe {
            return Ok(false);
        }
        return Err(e);
    }
    loop {
        match writer.flush() {
            Ok(()) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return Ok(false),
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Runs the newline-delimited JSON-RPC stdio loop until EOF on `reader` or broken pipe on `writer`.
pub fn serve_stdio<B, R, W>(server: &mut Server<B>, mut reader: R, mut writer: W) -> io::Result<()>
where
    B: ToolBackend,
    R: BufRead,
    W: Write,
{
    serve_stdio_with_limit(server, &mut reader, &mut writer, MAX_LINE_BYTES)
}

pub fn serve_stdio_with_limit<B, R, W>(
    server: &mut Server<B>,
    reader: &mut R,
    writer: &mut W,
    max_line_bytes: usize,
) -> io::Result<()>
where
    B: ToolBackend,
    R: BufRead,
    W: Write,
{
    loop {
        match read_bounded_line(reader, max_line_bytes)? {
            ReadLineStatus::Eof => return Ok(()),
            ReadLineStatus::TooLong => {
                let err = error_json(
                    server.unreadable_error_id(),
                    INVALID_REQUEST,
                    &format!("Request exceeds maximum size of {max_line_bytes} bytes"),
                    None,
                );
                if !write_response_line(writer, &err)? {
                    return Ok(());
                }
            }
            ReadLineStatus::Line(mut raw) => {
                if raw.last() == Some(&b'\r') {
                    raw.pop();
                }
                match std::str::from_utf8(&raw) {
                    Ok(line) => {
                        if let Some(reply) = server.handle_line(line)
                            && !write_response_line(writer, &reply)?
                        {
                            return Ok(());
                        }
                    }
                    Err(_) => {
                        let err = error_json(
                            server.unreadable_error_id(),
                            PARSE_ERROR,
                            "Parse error: request is not valid UTF-8",
                            None,
                        );
                        if !write_response_line(writer, &err)? {
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
}
