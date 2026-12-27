use std::{
    alloc::{GlobalAlloc, Layout, System},
    collections::BTreeMap,
    io::{self, BufRead, Read},
    sync::atomic::{AtomicUsize, Ordering},
};

use screenz_mcp::{
    CallOutcome, INVALID_REQUEST, Server, ServerInfo, ToolBackend, ToolDef, Value, json,
    stdio::serve_stdio_with_limit,
};

struct CountingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            if new_size >= layout.size() {
                let diff = new_size - layout.size();
                let live = LIVE_BYTES.fetch_add(diff, Ordering::Relaxed) + diff;
                PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
            } else {
                LIVE_BYTES.fetch_sub(layout.size() - new_size, Ordering::Relaxed);
            }
        }
        next
    }
}

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

struct DummyBackend;

impl ToolBackend for DummyBackend {
    fn server_info(&self) -> ServerInfo {
        ServerInfo {
            name: "screenz".into(),
            version: "0.16.0".into(),
            instructions: String::new(),
        }
    }
    fn list_tools(&self) -> Vec<ToolDef> {
        Vec::new()
    }
    fn call_tool(&mut self, _name: &str, _arguments: &BTreeMap<String, Value>) -> CallOutcome {
        CallOutcome::UnknownTool
    }
}

/// Streams `remaining_filler` bytes of `'a'` followed by `tail` without allocating a giant buffer.
struct StreamingGiantLineReader {
    chunk: [u8; 8192],
    remaining_filler: usize,
    tail: &'static [u8],
    tail_pos: usize,
}

impl Read for StreamingGiantLineReader {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        unreachable!("serve_stdio uses BufRead::fill_buf")
    }
}

impl BufRead for StreamingGiantLineReader {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.remaining_filler > 0 {
            let n = self.remaining_filler.min(self.chunk.len());
            return Ok(&self.chunk[..n]);
        }
        Ok(&self.tail[self.tail_pos..])
    }

    fn consume(&mut self, amt: usize) {
        if self.remaining_filler > 0 {
            self.remaining_filler -= amt;
        } else {
            self.tail_pos += amt;
        }
    }
}

#[test]
fn rejects_oversized_line_without_buffering_it_in_memory() {
    let mut srv = Server::new(DummyBackend);
    let mut reader = StreamingGiantLineReader {
        chunk: [b'a'; 8192],
        remaining_filler: 16 * 1024 * 1024, // 16 MiB single line
        tail: b"\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n",
        tail_pos: 0,
    };
    let mut out = Vec::with_capacity(4096);

    let before = LIVE_BYTES.load(Ordering::SeqCst);
    PEAK_BYTES.store(before, Ordering::SeqCst);

    serve_stdio_with_limit(&mut srv, &mut reader, &mut out, 1024).unwrap();

    let peak_delta = PEAK_BYTES.load(Ordering::SeqCst).saturating_sub(before);
    assert!(
        peak_delta < 64 * 1024,
        "oversized 16 MiB line allocated {peak_delta} bytes above baseline (expected < 64 KiB)"
    );

    let text = std::str::from_utf8(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2);
    let err = json::parse(lines[0]).unwrap();
    assert_eq!(
        err.as_object().unwrap()["error"].as_object().unwrap()["code"].as_i64(),
        Some(INVALID_REQUEST)
    );
    let ok = json::parse(lines[1]).unwrap();
    assert_eq!(ok.as_object().unwrap()["id"].as_i64(), Some(9));
    assert!(ok.as_object().unwrap().contains_key("result"));
}
