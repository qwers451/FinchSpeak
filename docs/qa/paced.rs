use finch_screen::{EncodeOutcome, H264VideoEncoder, VideoEncoderConfig};
fn main() {
    for (w, h, fps, bps) in [
        (1920, 1080, 30, 5184000),
        (1280, 720, 30, 5184000),
        (960, 540, 30, 5184000),
    ] {
        for mode in 0..2 {
            let mut e = H264VideoEncoder::with_config(VideoEncoderConfig {
                width: w,
                height: h,
                fps,
                bitrate_bps: bps,
            })
            .unwrap();
            let mut yuv = vec![128; (w * h * 3 / 2) as usize];
            let mut bytes = 0;
            let mut good = 0;
            let mut gap = 0;
            let mut maxgap = 0;
            let mut seed = 123u32;
            let mut ms = 0.;
            let tick = std::time::Instant::now();
            let mut i = 0usize;
            let mut gap_ms = 0;
            let mut prev = tick;
            let mut attempts = 0;
            let mut skipped = 0;
            let mut peak = 0.;
            while tick.elapsed().as_secs_f64() < 8. {
                i = (tick.elapsed().as_secs_f64() * 30.) as usize;
                attempts += 1;
                for y in 0..h as usize {
                    for x in 0..w as usize {
                        let cell = ((x + i * 6) / 8).wrapping_mul(2654435761)
                            ^ ((y + i * 4) / 16).wrapping_mul(40503);
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        yuv[y * w as usize + x] = match mode {
                            0 => ((cell % 140) + ((seed >> 28) as usize)) as u8,
                            1 => ((cell % 140) + ((seed >> 26) as usize)) as u8,
                            _ => (seed >> 24) as u8,
                        };
                    }
                }
                let start = std::time::Instant::now();
                match e.encode_frame(&yuv).unwrap() {
                    EncodeOutcome::Frame(frame) => {
                        bytes += frame.data.len();
                        good += 1;
                        gap_ms = gap_ms.max(prev.elapsed().as_millis());
                        prev = std::time::Instant::now();
                        gap = 0
                    }
                    EncodeOutcome::Skipped => {
                        skipped += 1;
                        gap += 1;
                        maxgap = maxgap.max(gap)
                    }
                }
                let cost = start.elapsed().as_secs_f64() * 1000.;
                ms += cost;
                if cost > peak {
                    peak = cost;
                }
                std::thread::sleep(std::time::Duration::from_secs_f64(
                    ((i + 1) as f64 / 30. - tick.elapsed().as_secs_f64()).max(0.),
                ));
            }
            println!("width={w} mode={mode} attempts={attempts} good={good} skips={skipped} fps={:.2} gap_ms={gap_ms} avg_ms={:.1} peak_ms={peak:.1}",good as f64/tick.elapsed().as_secs_f64(),ms/attempts as f64);
        }
    }
}
