//! Transfer memory does not grow with the file. Measured with a counting allocator, so this
//! test lives in its own binary. The in-process server keeps no file content here.

mod common;
#[path = "common/rig.rs"]
mod rig;

use common::sftp::{Fs, Node, HOME};
use rig::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

struct Counting;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), SeqCst) + layout.size();
        PEAK.fetch_max(live, SeqCst);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), SeqCst);
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Extra bytes at the peak while moving `size` bytes down and then up.
async fn peak(rig: &Rig, fs: &Fs, size: u64) -> usize {
    let path = format!("{HOME}/f{size}");
    fs.add(&path, Node::Synthetic(size), 0o644);
    let base = LIVE.load(SeqCst);
    PEAK.store(base, SeqCst);

    let mut read = rig.open(&path).await.unwrap();
    let mut got = 0;
    while let Some(chunk) = read.chunks.recv().await {
        got += chunk.unwrap().len() as u64;
    }
    assert_eq!(got, size);

    let upload = rig.upload(&format!("{path}.up"), false).await;
    let piece = vec![0u8; 1 << 20];
    for _ in 0..size >> 20 {
        assert!(upload.send(&piece).await);
    }
    assert_eq!(upload.finish().await, Ok(size));
    PEAK.load(SeqCst).saturating_sub(base)
}

#[tokio::test]
async fn memory_does_not_grow_with_file_size() {
    let fs = Fs::default();
    fs.lock().sink = true;
    let rig = connect(fake(&fs), &[]).await;
    peak(&rig, &fs, 1 << 20).await;
    let small = peak(&rig, &fs, 16 << 20).await;
    let large = peak(&rig, &fs, 128 << 20).await;
    let mib = |n: usize| n as f64 / (1 << 20) as f64;
    eprintln!(
        "peak extra heap (client and test server): 16 MiB file {:.2} MiB, 128 MiB file {:.2} MiB",
        mib(small),
        mib(large)
    );
    assert!(large < 24 << 20, "{large}");
    assert!(large < small + (8 << 20), "{small} {large}");
}
