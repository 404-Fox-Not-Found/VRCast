// Draws transparent visualizer frames and feeds them to FFmpeg over a local socket.
use std::{collections::VecDeque, f32::consts::TAU, io::Write, net::TcpListener, sync::Mutex, thread};
use std::time::{Duration, Instant};

pub const W: usize = 640;
pub const H: usize = 360;

#[derive(Clone, PartialEq)]
pub struct Look { pub style: String, pub fill: bool, pub gain: f32, pub opacity: f32, pub dim: f32, pub seed: u32, pub cycle: bool }

impl Default for Look {
    fn default() -> Self { Look { style: "bars".into(), fill: false, gain: 1.0, opacity: 0.85, dim: 0.0, seed: 1, cycle: true } }
}

pub static LOOK: Mutex<Option<Look>> = Mutex::new(None);
pub static AUDIO: Mutex<VecDeque<[f32; 2]>> = Mutex::new(VecDeque::new());

fn color(look: &Look, pos: f32, time: f32) -> [u8; 3] {
    let start = (look.seed.wrapping_mul(2_654_435_761) >> 16) as f32 / 65536.0;
    let spread = 0.25 + (look.seed % 5) as f32 * 0.18;
    let hue = (start + pos * spread + if look.cycle { time * 0.04 } else { 0.0 }).fract() * 6.0;
    [5.0f32, 3.0, 1.0].map(|n| {
        let k = (n + hue) % 6.0;
        (255.0 * (1.0 - 0.85 * k.min(4.0 - k).clamp(0.0, 1.0))) as u8
    })
}

fn rect(f: &mut [u8], x: usize, y: usize, w: usize, h: usize, c: [u8; 3], a: u8) {
    for row in y.min(H)..(y + h).min(H) {
        for col in x.min(W)..(x + w).min(W) {
            f[(row * W + col) * 4..][..4].copy_from_slice(&[c[0], c[1], c[2], a]);
        }
    }
}

// Strength of one frequency (Goertzel algorithm).
fn strength(samples: &[[f32; 2]], hz: f32) -> f32 {
    let k = 2.0 * (TAU * hz / 48000.0).cos();
    let (mut a, mut b) = (0.0f32, 0.0f32);
    for (i, s) in samples.iter().enumerate() {
        let window = 0.5 - 0.5 * (TAU * i as f32 / samples.len() as f32).cos();
        (a, b) = ((s[0] + s[1]) * 0.5 * window + k * a - b, a);
    }
    (a * a + b * b - k * a * b).max(0.0).sqrt() * 4.0 / samples.len() as f32
}

fn draw(f: &mut [u8], look: &Look, audio: &[[f32; 2]], level: f32, time: f32) {
    let back = (look.dim * 255.0) as u8;
    let alpha = (look.opacity * 255.0) as u8;
    if look.style == "spectrum" {
        // Scroll the previous picture left to make room for a new column.
        for row in f.chunks_exact_mut(W * 4) { row.copy_within(16.., 0); }
        rect(f, W - 4, 0, 4, H, [0; 3], back);
    } else {
        for p in f.chunks_exact_mut(4) { p.copy_from_slice(&[0, 0, 0, back]); }
    }
    if audio.len() < 2048 || look.style == "off" { return; }
    let height = if look.fill { H } else { H / 3 };
    let top = H - height;
    let gain = look.gain / level; // automatic leveling, then your sensitivity
    let band = |i: usize, n: usize| (strength(audio, 50.0 * 240f32.powf(i as f32 / n as f32))
        * gain * (1.0 + 5.0 * i as f32 / n as f32)).min(1.0).sqrt();
    match look.style.as_str() {
        "bars" => for i in 0..40 {
            let h = (band(i, 40) * height as f32) as usize;
            rect(f, i * 16 + 2, H - h, 12, h, color(look, i as f32 / 40.0, time), alpha);
        },
        "wave" => for x in 0..W {
            let s = audio[x * 2];
            let y = top as f32 + height as f32 * (0.5 - ((s[0] + s[1]) * 0.25 * gain).clamp(-0.49, 0.49));
            let mid = top + height / 2;
            let y = y as usize;
            rect(f, x, y.min(mid), 1, y.abs_diff(mid) + 4, color(look, x as f32 / W as f32, time), alpha);
        },
        "scope" => for (i, s) in audio.iter().enumerate() {
            let half = height as f32 / 2.0;
            let x = W as f32 / 2.0 + ((s[0] - s[1]) * gain * half).clamp(-half, half);
            let y = top as f32 + half - ((s[0] + s[1]) * 0.5 * gain * half).clamp(-half, half);
            rect(f, x as usize, y as usize, 3, 3, color(look, i as f32 / 2048.0, time), alpha);
        },
        _ => for i in 0..45 {
            let v = band(i, 45);
            let step = height / 45 + 1;
            let y = H.saturating_sub((i + 1) * height / 45);
            let a = (v * alpha as f32) as u8;
            if a > back { rect(f, W - 4, y, 4, step, color(look, v * 0.6, time), a); }
        },
    }
}

// Returns the port FFmpeg should connect to.
pub fn start() -> std::io::Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    thread::spawn(move || {
        let Ok((mut socket, _)) = listener.accept() else { return };
        let mut frame = vec![0u8; W * H * 4];
        let (start, mut count, mut level) = (Instant::now(), 0u32, 0.05f32);
        loop {
            let audio: Vec<[f32; 2]> = AUDIO.lock().unwrap().iter().copied().collect();
            let peak = audio.iter().fold(0f32, |m, s| m.max(s[0].abs()).max(s[1].abs()));
            level = (level * 0.98).max(peak).max(0.02);
            let look = LOOK.lock().unwrap().clone().unwrap_or_default();
            draw(&mut frame, &look, &audio, level, count as f32 / 30.0);
            if socket.write_all(&frame).is_err() { return; }
            count += 1;
            let next = start + Duration::from_secs_f64(count as f64 / 30.0);
            thread::sleep(next.saturating_duration_since(Instant::now()));
        }
    });
    Ok(port)
}
