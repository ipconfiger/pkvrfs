#![no_main]

use std::io;
use std::pin::Pin;
use std::sync::OnceLock;
use std::task::{Context, Poll};

use kvs3_common::s3::http1::fuzz_api;
use kvs3_common::s3::RangeRowTarget;
use libfuzzer_sys::fuzz_target;
use tokio::io::{AsyncRead, ReadBuf};

struct ChunkReader<'a> {
    data: &'a [u8],
    pos: usize,
    chunk: usize,
}

impl<'a> ChunkReader<'a> {
    fn new(data: &'a [u8], chunk: usize) -> Self {
        Self {
            data,
            pos: 0,
            chunk: chunk.max(1),
        }
    }
}

impl AsyncRead for ChunkReader<'_> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.pos >= self.data.len() || buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let take = (self.data.len() - self.pos)
            .min(buf.remaining())
            .min(self.chunk);
        let start = self.pos;
        self.pos += take;
        buf.put_slice(&self.data[start..self.pos]);
        Poll::Ready(Ok(()))
    }
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("build tokio runtime")
    })
}

fn find_header_value<'a>(stream: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let head_end = stream
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(stream.len());
    let head = &stream[..head_end];
    let mut lines = head.split(|b| *b == b'\n');
    lines.next()?;
    let mut found = None;
    for line in lines {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let Some(colon) = line.iter().position(|b| *b == b':') else {
            continue;
        };
        if line[..colon].eq_ignore_ascii_case(name.as_bytes()) {
            let mut v = &line[colon + 1..];
            while let Some((f, rest)) = v.split_first() {
                if f.is_ascii_whitespace() {
                    v = rest;
                } else {
                    break;
                }
            }
            while let Some((l, rest)) = v.split_last() {
                if l.is_ascii_whitespace() {
                    v = rest;
                } else {
                    break;
                }
            }
            // httparse/raw_header keep the last occurrence of a repeated header.
            found = Some(v);
        }
    }
    found
}

fn content_length(stream: &[u8]) -> Option<usize> {
    let v = find_header_value(stream, "content-length")?;
    std::str::from_utf8(v).ok()?.parse::<usize>().ok()
}

fn content_range(stream: &[u8]) -> Option<(u64, u64, Option<u64>)> {
    let v = find_header_value(stream, "content-range")?;
    let s = std::str::from_utf8(v).ok()?;
    fuzz_api::parse_content_range(s)
}

const SENTINEL: u8 = 0xA5;
const CAP: usize = 4096;

fuzz_target!(|data: &[u8]| {
    if data.len() < 4 {
        return;
    }
    // First byte selects the parser; next two bytes set the chunked-read size;
    // the rest is an arbitrary response stream.
    let func = data[0] % 10;
    let chunk = u16::from_le_bytes([data[1], data[2]]) as usize;
    let stream_bytes = &data[3..];
    let rt = runtime();
    match func {
        0 | 1 | 2 => {
            let is_head = func == 1;
            let want_headers = func != 2;
            let max_body = 1 << 20;
            let mut reader = ChunkReader::new(stream_bytes, chunk);
            let res = rt.block_on(fuzz_api::read_response(
                &mut reader,
                is_head,
                want_headers,
                max_body,
            ));
            if let Ok(resp) = res {
                let no_body = is_head
                    || (100..200).contains(&resp.status)
                    || resp.status == 204
                    || resp.status == 304;
                if no_body {
                    assert!(resp.body.is_empty());
                } else if let Some(cl) = resp
                    .headers
                    .get("content-length")
                    .and_then(|v| v.parse::<usize>().ok())
                {
                    assert_eq!(resp.body.len(), cl);
                }
            }
        }
        3 | 4 | 5 => {
            let rdma = func == 5;
            let cl = content_length(stream_bytes).unwrap_or(0);
            let expected_len = if func == 4 { cl.wrapping_add(1) } else { cl };
            let dst_len = expected_len.min(CAP);
            let mut guarded = vec![SENTINEL; 64 + dst_len + 64];
            let (front, rest) = guarded.split_at_mut(64);
            let (dst, back) = rest.split_at_mut(dst_len);
            let mut reader = ChunkReader::new(stream_bytes, chunk);
            let res = rt.block_on(fuzz_api::perform_into(&mut reader, expected_len, rdma, dst));
            assert!(front.iter().all(|b| *b == SENTINEL));
            assert!(back.iter().all(|b| *b == SENTINEL));
            if let Ok(out) = res {
                assert!(out.error_body_len <= 64 * 1024);
                // An explicit RDMA decline with HTTP 200 is a fallback signal
                // (the caller retries over plain HTTP), not a body outcome.
                if out.status == 200 && !out.rdma_declined {
                    assert_eq!(out.bytes_read, expected_len);
                    if out.bytes_read <= dst_len {
                        assert_eq!(
                            out.xxh3,
                            fuzz_api::xxh3_hex(&guarded[64..64 + out.bytes_read])
                        );
                    }
                }
            }
        }
        6 => {
            let (cs, ce, _total) = content_range(stream_bytes).unwrap_or((0, 0, None));
            let req_start = cs;
            let req_end = ce.max(cs);
            let req_len = req_end
                .checked_sub(req_start)
                .and_then(|d| d.checked_add(1))
                .unwrap_or(0);
            let len1 = ((req_len / 2) as usize).min(CAP / 2);
            let len2 = ((req_len - len1 as u64) as usize).min(CAP / 2);
            let mut g1 = vec![SENTINEL; 64 + len1 + 64];
            let mut g2 = vec![SENTINEL; 64 + len2 + 64];
            let (f1, r1) = g1.split_at_mut(64);
            let (d1, b1) = r1.split_at_mut(len1);
            let (f2, r2) = g2.split_at_mut(64);
            let (d2, b2) = r2.split_at_mut(len2);
            let mut rows = [
                RangeRowTarget {
                    abs_off: req_start,
                    dst: d1,
                },
                RangeRowTarget {
                    abs_off: req_start.saturating_add(len1 as u64),
                    dst: d2,
                },
            ];
            let mut reader = ChunkReader::new(stream_bytes, chunk);
            let res = rt.block_on(fuzz_api::perform_range(
                &mut reader,
                req_start,
                req_end,
                &mut rows,
            ));
            drop(rows);
            assert!(f1.iter().all(|b| *b == SENTINEL));
            assert!(b1.iter().all(|b| *b == SENTINEL));
            assert!(f2.iter().all(|b| *b == SENTINEL));
            assert!(b2.iter().all(|b| *b == SENTINEL));
            if let Ok((out, _reusable)) = res {
                if let Some(cl) = content_length(stream_bytes) {
                    assert_eq!(out.bytes_read, cl as u64);
                }
                assert_eq!(out.row_bytes, vec![len1, len2]);
                assert_eq!(out.row_xxh3.len(), 2);
                assert_eq!(
                    out.row_xxh3[0],
                    fuzz_api::xxh3_hex(&g1[64..64 + out.row_bytes[0]])
                );
                assert_eq!(
                    out.row_xxh3[1],
                    fuzz_api::xxh3_hex(&g2[64..64 + out.row_bytes[1]])
                );
            }
        }
        7 => {
            let (deleted, errors) = fuzz_api::parse_delete(stream_bytes);
            let _ = (deleted.len(), errors.len());
        }
        8 => {
            let _ = fuzz_api::parse_list(stream_bytes);
        }
        _ => {
            let s = String::from_utf8_lossy(stream_bytes);
            let _ = fuzz_api::parse_upload_id(stream_bytes);
            let _ = fuzz_api::parse_content_range(&s);
            let _ = fuzz_api::parse_last_modified_ms(&s);
            let _ = fuzz_api::parse_url(&s);
            let _ = fuzz_api::parse_list(stream_bytes);
            let _ = fuzz_api::parse_delete(stream_bytes);
        }
    }
});
