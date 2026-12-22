use super::*;

/// Conversion, resize, software H.264 and packetization, without network or display.
#[test]
#[ignore = "manual paced release measurement, 3 x 6 x 8 seconds"]
fn paced_adaptive_video() {
    for run in 1..=3 {
        for (width, height) in [(1920, 1080), (1280, 720), (960, 540)] {
            for mode in [0, 1] {
                let mut p = ScreenPacketizer::new(
                    ShareConfig {
                        fps: 30,
                        bitrate_bps: Some(5_184_000),
                    },
                    1,
                    2,
                );
                let mut load = EncodeLoad::default();
                let mut seed = 123u32;
                let start = Instant::now();
                let mut window = start;
                let mut prev = start;
                let (mut output, mut skipped, mut dropped, mut max_gap, mut warm) = (0, 0, 0, 0, 0);
                while start.elapsed() < Duration::from_secs(8) {
                    let i = (start.elapsed().as_secs_f64() * 30.) as usize;
                    let mut data = vec![255; (width * height * 4) as usize];
                    for (n, pixel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let x = n % width as usize;
                        let y = n / width as usize;
                        let cell = ((x + i * 6) / 8).wrapping_mul(2654435761)
                            ^ ((y + i * 4) / 16).wrapping_mul(40503);
                        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                        let luma = (cell % 140) as u8 + (seed >> (28 - mode * 2)) as u8;
                        pixel[..3].fill(luma);
                    }
                    let frame = RawFrame::new(width, height, PixelFormat::Bgra, Bytes::from(data));
                    let at = Instant::now();
                    let ms = start.elapsed().as_millis() as u32;
                    let out = p.push_frame(&frame, ms, 1200).unwrap();
                    load.fresh += 1;
                    load.attempts += 1;
                    load.total += at.elapsed();
                    match out {
                        OutgoingVideo::Skipped => {
                            load.skipped += 1;
                            skipped += 1;
                        }
                        OutgoingVideo::Dropped => dropped += 1,
                        _ => {
                            max_gap = max_gap.max(prev.elapsed().as_millis());
                            prev = Instant::now();
                            output += 1;
                            if ms >= 4000 {
                                warm += 1;
                            }
                        }
                    }
                    let span = window.elapsed();
                    if load.ready(span) {
                        if let Some(limit) = load.resize(p.dimensions().unwrap(), span) {
                            p.lower_resolution(limit, ms);
                        }
                        load = EncodeLoad::default();
                        window = Instant::now();
                    }
                    let due = Duration::from_secs_f64((i + 1) as f64 / 30.);
                    std::thread::sleep(due.saturating_sub(start.elapsed()));
                }
                let fps = output as f64 / start.elapsed().as_secs_f64();
                let end = p.dimensions().unwrap().0;
                let gap = max_gap.max(prev.elapsed().as_millis());
                println!("adaptive run={run} width={width} mode={mode} end={end} good={output} skips={skipped} dropped={dropped} fps={fps:.2} warm={:.2} gap_ms={gap}", warm as f64/4.);
            }
        }
    }
}

/// Cost of the work before the encoder at common monitor sizes.
#[test]
#[ignore = "manual release measurement"]
fn scaling_cost() {
    for (width, height) in [(2560, 1440), (3840, 2160)] {
        let data: Vec<u8> = (0..width * height * 4).map(|i: u32| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
        let frame = RawFrame::new(width, height, PixelFormat::Bgra, Bytes::from(data));
        let mut times: Vec<_> = (0..40).map(|_| {
            let at = Instant::now();
            assert_eq!(fit_to_bgra(&frame, 1920, 1080).len(), 1920 * 1080 * 4);
            at.elapsed()
        }).collect();
        times.sort();
        println!("scale {width}x{height} to 1080p: median {:.1} ms, p95 {:.1} ms", times[20].as_secs_f64() * 1e3, times[38].as_secs_f64() * 1e3);
    }
}
