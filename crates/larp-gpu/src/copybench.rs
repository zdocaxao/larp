//! `LARP_COPY_BENCH=1`: once, on a thread of its own after the first copies
//! go up, the time the driver takes to record buffer copies, on a copy-queue
//! list and on a direct (graphics) list, with one source buffer and with
//! several, for 8 KiB and 64 B copies at scattered places. Nothing recorded
//! is executed: the lists are closed and dropped. It tells whether the copy
//! queue's sends (some 3,000 copies a frame, most of the submit path's time
//! in the city) would record faster on another kind of list.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// Whether `LARP_COPY_BENCH=1`.
fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_COPY_BENCH").is_ok_and(|v| v.trim() == "1"))
}

/// Starts the measurement once, if asked for.
pub(crate) fn once(device: &ID3D12Device) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if !on() {
        return;
    }
    STARTED.call_once(|| {
        // (The device is free-threaded.)
        let device = device.clone();
        let _ = std::thread::Builder::new().name("larp-copy-bench".into()).spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(20));
            if let Err(e) = run(&device) {
                tracing::warn!(error = %e, "copy bench: not measured");
            }
        });
    });
}

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a buffer.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made)? };
    made.ok_or_else(windows::core::Error::empty)
}

/// Microseconds per copy recorded, and the close's microseconds, the best
/// of three tries.
fn record(
    device: &ID3D12Device,
    kind: D3D12_COMMAND_LIST_TYPE,
    dst: &ID3D12Resource,
    srcs: &[ID3D12Resource],
    len: u64,
    copies: u64,
) -> windows::core::Result<(f64, f64)> {
    let mut best = (f64::MAX, f64::MAX);
    for _ in 0..3 {
        // SAFETY: plain creation of an allocator and a list on it, recorded
        // on this thread only, closed and dropped without being executed.
        unsafe {
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(kind)?;
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, kind, &allocator, None)?;
            let at = std::time::Instant::now();
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            for i in 0..copies {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                // Scattered over 48 MiB of the destination, 256-byte aligned.
                let to = ((seed >> 20) % (48 << 20)) & !255;
                let from = (i * len) % (4 << 20);
                list.CopyBufferRegion(dst, to, &srcs[i as usize % srcs.len()], from, len);
            }
            let recorded = at.elapsed().as_secs_f64() * 1e6 / copies as f64;
            let at = std::time::Instant::now();
            list.Close()?;
            let closed = at.elapsed().as_secs_f64() * 1e6;
            best = (best.0.min(recorded), best.1.min(closed));
        }
    }
    Ok(best)
}

fn run(device: &ID3D12Device) -> windows::core::Result<()> {
    let dst = buffer(device, D3D12_HEAP_TYPE_DEFAULT, 64 << 20, D3D12_RESOURCE_STATE_COMMON)?;
    let srcs: Vec<ID3D12Resource> = (0..8)
        .map(|_| buffer(device, D3D12_HEAP_TYPE_UPLOAD, 8 << 20, D3D12_RESOURCE_STATE_GENERIC_READ))
        .collect::<windows::core::Result<_>>()?;
    let copies = 3000;
    let mut text = Vec::new();
    for (name, kind) in [("copy list", D3D12_COMMAND_LIST_TYPE_COPY), ("direct list", D3D12_COMMAND_LIST_TYPE_DIRECT)] {
        for (sources, len) in [(1usize, 8192u64), (8, 8192), (1, 64), (8, 64)] {
            let (per, close) = record(device, kind, &dst, &srcs[..sources], len, copies)?;
            text.push(format!("{name}, {sources} source buffer(s), {len} B: {per:.2} us a copy, close {close:.0} us"));
        }
    }
    tracing::info!("copy bench (LARP_COPY_BENCH=1), {copies} copies recorded, not executed: {}", text.join("; "));
    Ok(())
}
