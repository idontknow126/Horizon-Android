//! mimalloc against the system allocator, called directly: neither is this test
//! binary's global allocator. It ranks them on the machine it runs on only; musl's,
//! glibc's and Android's (Scudo) system allocators differ too much to stand in for
//! one another.

use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{Barrier, mpsc},
    time::{Duration, Instant},
};

/// A block and its layout, passed between threads.
struct Block(*mut u8, Layout);
// SAFETY: one thread owns the block at a time, and both allocators free from any thread.
unsafe impl Send for Block {}

fn allocate(heap: &dyn GlobalAlloc, size: usize) -> Block {
    let layout = Layout::from_size_align(size, 8).unwrap();
    // SAFETY: a layout of nonzero size; one write in each 4 KiB of the block.
    unsafe {
        let p = heap.alloc(layout);
        assert!(!p.is_null());
        for at in (0..size).step_by(4096) {
            p.add(at).write_volatile(at as u8);
        }
        Block(p, layout)
    }
}

fn free(heap: &dyn GlobalAlloc, block: Block) {
    // SAFETY: `block` came from `allocate` with this heap and is freed once.
    unsafe { heap.dealloc(block.0, block.1) }
}

fn next(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    (*seed >> 16) as usize
}

/// Small blocks, 16 to 1024 bytes, 256 live on each thread.
fn small(heap: &dyn GlobalAlloc, seed: &mut u64) {
    let mut live: Vec<Option<Block>> = (0..256).map(|_| None).collect();
    for _ in 0..20_000 {
        let at = next(seed) % live.len();
        if let Some(old) = live[at].take() {
            free(heap, old);
        }
        live[at] = Some(allocate(heap, 16 + next(seed) % 1009));
    }
    live.into_iter().flatten().for_each(|b| free(heap, b));
}

/// A mesh's vertices grown by doubling from 4 KiB to 32 to 512 KiB, then handed
/// to one other thread to free, as the workers hand meshes to the render thread.
fn meshes(heap: &dyn GlobalAlloc, seed: &mut u64, out: &mpsc::SyncSender<Block>) {
    for _ in 0..60 {
        let last = (32 * 1024) << (next(seed) % 5);
        let mut block = allocate(heap, 4096);
        while block.1.size() < last {
            let bigger = allocate(heap, block.1.size() * 2);
            free(heap, std::mem::replace(&mut block, bigger));
        }
        out.send(block).unwrap();
    }
}

/// One round on `threads` threads: from the start they share until all blocks are freed.
fn round(heap: &(dyn GlobalAlloc + Sync), threads: u64, mesh: bool) -> Duration {
    let start = Barrier::new(threads as usize + 1);
    let (send, receive) = mpsc::sync_channel::<Block>(64);
    std::thread::scope(|s| {
        for t in 0..threads {
            let (start, send) = (&start, send.clone());
            s.spawn(move || {
                let mut seed = 0x9E37_79B9_7F4A_7C15 ^ (t + 1);
                start.wait();
                if mesh {
                    meshes(heap, &mut seed, &send);
                } else {
                    small(heap, &mut seed);
                }
            });
        }
        drop(send);
        start.wait();
        let begun = Instant::now();
        // Ends once every worker has dropped its sender.
        receive.iter().for_each(|b| free(heap, b));
        begun.elapsed()
    })
}

#[test]
#[ignore = "benchmark"]
fn mimalloc_against_the_system_allocator() {
    super::configure_allocator();
    let heaps: [&(dyn GlobalAlloc + Sync); 2] = [&System, &super::ALLOCATOR];
    for (name, mesh) in [("small blocks", false), ("mesh buffers", true)] {
        for threads in [1, 6] {
            let mut times = [Vec::new(), Vec::new()];
            for i in 0..42 {
                for which in [i % 2, 1 - i % 2] {
                    times[which].push(round(heaps[which], threads, mesh).as_secs_f64() * 1e3);
                }
            }
            let [system, mimalloc] = times.map(|mut t| {
                t.sort_by(f64::total_cmp);
                t[t.len() / 2]
            });
            println!(
                "{name}, {threads} threads: median system {system:.2} ms, mimalloc {mimalloc:.2} ms ({:.2}x)",
                system / mimalloc
            );
        }
    }
}
