#[cfg(target_os = "linux")]
fn main() {
    use browser_surface::{Layout, memory::Writer};
    use std::time::Instant;

    const ROUNDS: usize = 600;
    for (width, height) in [(1920, 1080), (3840, 2160)] {
        let layout = Layout::new(width, height).expect("a valid size");
        let (mut writer, _memory) = Writer::create(layout).expect("shared memory");
        let frames: Vec<Vec<u8>> = (0..4).map(|shade| vec![shade; layout.slot_len().expect("a valid size")]).collect();
        let mut times: Vec<f64> = (0..ROUNDS)
            .map(|round| {
                let started = Instant::now();
                assert!(writer.copy(round as u32 % layout.slots, layout.whole(), &frames[round % frames.len()]));
                started.elapsed().as_secs_f64() * 1000.
            })
            .collect();
        times.sort_by(f64::total_cmp);
        println!("{width}x{height}: p50 {:.2} ms, p95 {:.2} ms", times[ROUNDS / 2], times[ROUNDS * 95 / 100]);
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
