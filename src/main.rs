#![windows_subsystem = "windows"] // no console window

use std::collections::VecDeque;
use std::error::Error;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use eframe::egui;
use std::os::windows::process::CommandExt;
use std::sync::OnceLock;
use wasapi::*;
mod viz;
mod update;

type Res<T> = Result<T, Box<dyn Error>>;
static STATUS: Mutex<String> = Mutex::new(String::new());
static URL: Mutex<String> = Mutex::new(String::new());
static PREVIEW: Mutex<Option<Vec<u8>>> = Mutex::new(None); // newest 480x270 RGB frame
static LIVE: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);

static LOG: OnceLock<(PathBuf, fs::File)> = OnceLock::new();

fn start_log() -> Res<()> {
    let name = chrono::Local::now().format("vrcast-%Y-%m-%d_%H-%M-%S.log").to_string();
    let path = env::current_exe()?.with_file_name(name);
    let file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
    let _ = LOG.set((path, file));
    std::panic::set_hook(Box::new(|p| log(&p.to_string())));
    log("vrcast started");
    Ok(())
}

fn log(msg: &str) {
    if let Some((_, mut file)) = LOG.get().map(|(p, f)| (p, f)) {
        let _ = writeln!(file, "{} {msg}", chrono::Local::now().format("%Y-%m-%d %H:%M:%S"));
    }
}

fn status(s: impl Into<String>) {
    let s = s.into();
    log(&s);
    *STATUS.lock().unwrap() = s;
}

// Runs a program without popping up a console window.
fn cmd(name: &str) -> Command {
    let mut c = Command::new(name);
    c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    c
}

// Same, with the program's output going to the log file.
fn logged(name: &str) -> Command {
    let mut c = cmd(name);
    if let Some((_, file)) = LOG.get() {
        if let (Ok(out), Ok(err)) = (file.try_clone(), file.try_clone()) { c.stdout(out).stderr(err); }
    }
    c
}


#[derive(Default, Clone, PartialEq)]
struct Config { app: String, image: String, mode: String, token: String, host: String, port: u16, look: viz::Look, logo: String, messages: [String; 5], selected: usize, minutes: u32, after: usize, auto_update: bool, retro: String, styles: [Style; 5], cdn_key: String, cdn_name: String }

#[derive(Default, Clone, PartialEq)]
struct Style { color: [u8; 3], font: usize, size: u32 }

const FONTS: [(&str, &str); 5] = [("Arial", "arialbd.ttf"), ("Impact", "impact.ttf"), ("Comic Sans", "comicbd.ttf"),
    ("Consolas", "consolab.ttf"), ("Times", "timesbd.ttf")];

// ---- Settings live in vrcast.ini next to the exe ----
fn ini_path() -> Res<PathBuf> { Ok(env::current_exe()?.with_file_name("vrcast.ini")) }

fn load() -> Res<Config> {
    let mut c = Config { mode: "4".into(), port: 8787, retro: "off".into(), styles: std::array::from_fn(|_| Style { color: [255; 3], font: 0, size: 52 }), minutes: 5, auto_update: true,
        messages: ["We will be back in {x} minutes", "Starting in {x} minutes", "Taking a short break",
            "Thanks for listening!", "Requests are open"].map(String::from), ..Default::default() };
    let text = match fs::read_to_string(ini_path()?) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => { save(&c)?; return Ok(c); }
        Err(e) => return Err(e.into()),
    };
    // trim_start_matches drops the marker some editors put at the start of a file
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.starts_with([';', '#', '[']) { continue; }
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim().trim_matches('"');
        match k.trim() {
            "app" => c.app = v.into(),
            "image" => c.image = v.into(),
            "mode" => c.mode = v.into(),
            "token" => c.token = v.into(),
            "host" => c.host = v.into(),
            "port" => c.port = v.parse().unwrap_or(8787),
            "visualizer" => c.look.style = v.into(),
            "fill_screen" => c.look.fill = v == "on",
            "sensitivity" => c.look.gain = v.parse().unwrap_or(1.0),
            "opacity" => c.look.opacity = v.parse().unwrap_or(0.85),
            "darken" => c.look.dim = v.parse().unwrap_or(0.0),
            "color_seed" => c.look.seed = v.parse().unwrap_or(1),
            "color_cycle" => c.look.cycle = v == "on",
            "logo" => c.logo = v.into(),
            "selected_message" => c.selected = v.parse().unwrap_or(0).min(5),
            "auto_update" => c.auto_update = v != "off",
            "retro" => c.retro = v.to_lowercase(),
            "vrcdn_key" => c.cdn_key = v.into(),
            "vrcdn_name" => c.cdn_name = v.into(),
            "after_timer" => c.after = v.parse().unwrap_or(0).min(5),
            "minutes" => c.minutes = v.parse().unwrap_or(5),
            k if k.starts_with("style") => {
                let n: usize = k[5..].parse().unwrap_or(0);
                let p: Vec<&str> = v.split(',').collect();
                if (1..=5).contains(&n) && p.len() == 3 {
                    let rgb = u32::from_str_radix(p[0].trim_start_matches('#'), 16).unwrap_or(0xFFFFFF).to_be_bytes();
                    c.styles[n - 1] = Style { color: [rgb[1], rgb[2], rgb[3]],
                        font: FONTS.iter().position(|f| f.0 == p[1]).unwrap_or(0),
                        size: p[2].parse().unwrap_or(52).clamp(20, 120) };
                }
            }
            k => if let Some(n) = k.strip_prefix("message").and_then(|n| n.parse::<usize>().ok()) {
                if (1..=5).contains(&n) { c.messages[n - 1] = v.replace("\\n", "\n"); }
            }
        }
    }
    Ok(c)
}

fn save(c: &Config) -> Res<()> {
    let mut text = format!("; vrcast settings. Close vrcast before editing this file.
[vrcast]
; program to capture, e.g. spotify.exe
app={}
; full path to an image, GIF or video. Empty = black
image={}
; bars, wave, scope, spectrum or off
visualizer={}
; on = the visualizer replaces the background
fill_screen={}
sensitivity={}
opacity={}
; 0 to 1, darkens the background behind the visualizer
darken={}
color_seed={}
color_cycle={}
; 1=Local/LAN  2=Tailscale  3=Tailscale Funnel  4=Cloudflare quick  5=Cloudflare named  6=VRCDN
mode={}
port={}
; only for mode 5. Keep the token private
token={}
host={}
", c.app, c.image, c.look.style, if c.look.fill { "on" } else { "off" }, c.look.gain, c.look.opacity, c.look.dim,
        c.look.seed, if c.look.cycle { "on" } else { "off" }, c.mode, c.port, c.token, c.host);
    text += &format!("; image in the top right corner, ideally a transparent PNG\nlogo={}\n; 0 = no message, 1 to 5 = show that one. {{x}} becomes the minutes\nselected_message={}\nminutes={}\n",
        c.logo, c.selected, c.minutes);
    text += &format!("; message shown when the timer ends, 0 = none\nafter_timer={}\n", c.after);
    text += &format!("; on = download new versions at startup\nauto_update={}\n", if c.auto_update { "on" } else { "off" });
    text += &format!("; off, crt or vhs (4:3 retro look)\nretro={}\n", c.retro);
    text += &format!("; only for mode 6. Keep the stream key private\nvrcdn_key={}\nvrcdn_name={}\n", c.cdn_key, c.cdn_name);
    for (i, m) in c.messages.iter().enumerate() { text += &format!("message{}={}\n", i + 1, m.replace('\n', "\\n")); }
    for (i, st) in c.styles.iter().enumerate() {
        let [r, g, b] = st.color;
        text += &format!("style{}=#{r:02X}{g:02X}{b:02X},{},{}\n", i + 1, FONTS[st.font].0, st.size);
    }
    fs::write(ini_path()?, text.replace('\n', "\r\n"))?;
    Ok(())
}

fn installed(tool: &str, arg: &str) -> bool {
    cmd(tool).arg(arg).output().is_ok()
}

fn powershell(script: &str) -> Res<String> {
    let out = cmd("powershell").args(["-NoProfile", "-Command", script]).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// Root of the app's process tree, so child processes (browsers, Discord) are captured too.
fn find_pid(app: &str) -> Res<u32> {
    if app.is_empty() || app.contains(['\'', '"']) { return Err("Pick an app first".into()); }
    let script = format!("$p=@(Get-CimInstance Win32_Process -Filter \"Name='{app}'\"); \
        ($p | ?{{$p.ProcessId -notcontains $_.ParentProcessId}} | select -First 1).ProcessId");
    powershell(&script)?.parse().map_err(|_| format!("{app} is not running").into())
}

// ---- Tiny HTTP server for the HLS files ----
fn serve(stream: TcpStream, dir: &Path) -> Res<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(10)))?;
    let mut reader = BufReader::new(&stream);
    let mut first = String::new();
    reader.read_line(&mut first)?;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 2 { line.clear(); }

    let path = first.split_whitespace().nth(1).unwrap_or("").trim_start_matches('/');
    let name = path.split('?').next().unwrap_or("");
    // Only the playlist and segments, never arbitrary paths.
    let allowed = name == "live.m3u8" || (name.starts_with("live") && name.ends_with(".ts")
        && name[4..name.len() - 3].chars().all(|ch| ch.is_ascii_digit()));
    let body = if allowed && LIVE.load(SeqCst) { fs::read(dir.join(name)).ok() } else { None };
    let mut w = &stream;
    match body {
        Some(b) => {
            let kind = if name.ends_with(".ts") { "video/mp2t" } else { "application/vnd.apple.mpegurl" };
            write!(w, "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                Cache-Control: no-store\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n", b.len())?;
            if !first.starts_with("HEAD") { w.write_all(&b)?; }
        }
        None => write!(w, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?,
    }
    Ok(())
}

static TIMER: Mutex<Option<Instant>> = Mutex::new(None); // when the countdown ends
static NOTICE: Mutex<Option<Config>> = Mutex::new(None); // latest settings from the window

fn seconds_left() -> Option<u64> {
    TIMER.lock().unwrap().map(|end| end.saturating_duration_since(Instant::now()).as_secs_f64().ceil() as u64)
}

fn clock(secs: u64) -> String { format!("{}:{:02}", secs / 60, secs % 60) }

fn message(c: &Config) -> (usize, String) {
    let left = seconds_left();
    let index = if left == Some(0) { c.after } else { c.selected };
    let secs = left.unwrap_or(c.minutes as u64 * 60);
    let text = index.checked_sub(1).and_then(|i| c.messages.get(i));
    (index, text.map_or(" ".into(), |m| m.replace("{x}", &if left.is_some() { clock(secs) } else { c.minutes.to_string() }).replace("{t}", &clock(secs)) + " "))
}

fn stream_dir(port: u16) -> PathBuf { env::temp_dir().join(format!("vrcast-{port}")) }

// Swap the file in whole, so FFmpeg never reads a half-written one.
fn write_message(c: &Config) -> std::io::Result<()> {
    let dir = stream_dir(c.port);
    let (index, text) = message(c);
    for n in 1..=5 {
        fs::write(dir.join("msg.tmp"), if n == index { text.as_str() } else { " " })?;
        fs::rename(dir.join("msg.tmp"), dir.join(format!("msg{n}.txt")))?;
    }
    Ok(())
}

fn start_ffmpeg(c: &Config, dir: &Path) -> Res<Child> {
    let mut ff = logged("ffmpeg");
    ff.args(["-loglevel", "error", "-y"]);
    let windows = env::var("WINDIR").unwrap_or("C:\\Windows".into());
    fs::copy(Path::new(&windows).join("Fonts").join("arialbd.ttf"), dir.join("font.ttf"))?;
    for (i, (_, file)) in FONTS.iter().enumerate() {
        let fonts = Path::new(&windows).join("Fonts");
        if fs::copy(fonts.join(file), dir.join(format!("font{i}.ttf"))).is_err() {
            fs::copy(fonts.join("arialbd.ttf"), dir.join(format!("font{i}.ttf")))?;
        }
    }
    write_message(c)?;
    ff.current_dir(dir);
    if c.image.is_empty() {
        ff.args(["-re", "-f", "lavfi", "-i", "color=black:s=1280x720:r=30"]);
    } else {
        if !Path::new(&c.image).is_file() { return Err("Image file not found".into()); }
        let ext = c.image.rsplit('.').next().unwrap_or("").to_lowercase();
        if ["png", "jpg", "jpeg", "bmp"].contains(&ext.as_str()) {
            ff.args(["-loop", "1", "-framerate", "30"]);
        } else {
            ff.args(["-stream_loop", "-1"]);
        }
        ff.arg("-re").arg("-i").arg(std::path::absolute(&c.image)?);
    }
    let port = viz::start()?;
    ff.args(["-f", "rawvideo", "-pix_fmt", "rgba", "-s", "640x360", "-r", "30", "-i", &format!("tcp://127.0.0.1:{port}")]);
    ff.args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", "pipe:0",
    ]);
    let mut logo = "";
    if !c.logo.is_empty() {
        if !Path::new(&c.logo).is_file() { return Err("Logo file not found".into()); }
        ff.args(["-loop", "1", "-i"]).arg(std::path::absolute(&c.logo)?);
        logo = "[m];[3:v]scale=200:200:force_original_aspect_ratio=decrease,format=rgba[logo];[m][logo]overlay=W-w-24:24";
    }
    let text = c.styles.iter().enumerate().map(|(i, st)| {
        let [r, g, b] = st.color;
        let size = if c.retro == "off" { st.size } else { st.size * 3 / 4 };
        format!("drawtext=fontfile=font{}.ttf:textfile=msg{}.txt:reload=1:expansion=none:fontsize={size}:fontcolor=0x{r:02X}{g:02X}{b:02X}:\
            borderw=4:bordercolor=black:text_align=C:x=(w-text_w)/2:y=(h-text_h)/2", st.font, i + 1)
    }).collect::<Vec<_>>().join(",");
    let bg = "[0:v]scale=1280:720:force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2,fps=30";
    let graph = format!("{bg}[bg];[1:v]scale=1280:720:flags=neighbor[fx];[bg][fx]overlay=0:0{logo},{text},format=yuv420p[v]");
    // Retro looks: build the whole picture at 4:3, age it, then add black side bars.
    let effects = match c.retro.as_str() {
        "crt" => Some("rgbashift=rh=2:bh=-2,gblur=sigma=0.6,lenscorrection=k1=0.06:k2=0.04,drawgrid=w=2000:h=4:t=2:c=black@0.45,vignette=PI/4.5,noise=alls=6:allf=t"),
        "vhs" => Some("scale=640:480,scale=960:720,chromashift=cbh=4:crh=-3,eq=saturation=1.3:contrast=0.93:brightness=0.02,\
            MESSAGES,noise=alls=12:allf=t+u,drawgrid=w=2000:h=4:t=1:c=black@0.2,drawtext=fontfile=font.ttf:text=PLAY:x=50:y=40:fontsize=36:fontcolor=white"),
        _ => None,
    };
    let graph = match effects {
        Some(fx) => if fx.contains("MESSAGES") { graph.replacen(&format!(",{text}"), "", 1) } else { graph }
            .replace("force_original_aspect_ratio=decrease,pad=1280:720:(ow-iw)/2:(oh-ih)/2",
                "force_original_aspect_ratio=increase,crop=960:720")
            .replace("scale=1280:720", "scale=960:720")
            .replace(",format=yuv420p[v]", &format!(",{},pad=1280:720:160:0,format=yuv420p[v]", fx.replace("MESSAGES", &text))),
        None => graph,
    };
    // Split off a small, low frame rate copy of the picture for the in-app preview.
    let graph = format!("{};[full]split[v][p];[p]fps=10,scale=640:360[pv]", graph.replacen("[v]", "[full]", 1));
    ff.args(["-filter_complex", &graph, "-map", "[v]", "-map", "2:a",
        "-c:v", "libx264", "-preset", "veryfast", "-b:v", "1500k", "-maxrate", "2400k", "-bufsize", "700k", // keeps short bursts under 3500 kb/s with audio
        "-g", "60", "-keyint_min", "60", "-sc_threshold", "0",
        "-c:a", "aac", "-b:a", "192k",
        ]);
    // FFmpeg runs inside the stream folder, so plain file names work.
    if c.mode == "6" {
        // UDP never blocks, so this costs nothing until the relay starts listening.
        ff.args(["-f", "tee", &format!(
            "[f=hls:hls_time=2:hls_list_size=6:hls_flags=delete_segments+independent_segments]live.m3u8|[f=mpegts:onfail=ignore]udp://127.0.0.1:{}?pkt_size=1316", c.port)]);
    } else {
        ff.args(["-f", "hls", "-hls_time", "2", "-hls_list_size", "6",
            "-hls_flags", "delete_segments+independent_segments", "live.m3u8"]);
    }
    
    ff.args(["-map", "[pv]", "-f", "rawvideo", "-pix_fmt", "rgb24", "pipe:1"]);
    let mut child = ff.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut out = child.stdout.take().ok_or("no preview output")?;
    // This pipe must always be drained, or FFmpeg would stall.
    thread::spawn(move || {
        let mut frame = vec![0u8; 640 * 360 * 3];
        while out.read_exact(&mut frame).is_ok() {
            *PREVIEW.lock().unwrap() = Some(frame.clone());
        }
    });
    Ok(child)
}

fn announce(base: &str) {
    let url = format!("{base}/live.m3u8");
    log(&url);
    *URL.lock().unwrap() = url;
}

fn start_tunnel(c: &Config) -> Res<Option<Child>> {
    let port = c.port.to_string();
    let local = format!("http://127.0.0.1:{port}");
    let child = match c.mode.as_str() {
        "2" | "3" => {
            let status = cmd("tailscale").args(["status", "--json"]).output()?;
            let json = String::from_utf8_lossy(&status.stdout).into_owned();
            if let Some(name) = json.split("\"DNSName\":").nth(1).and_then(|s| s.split('"').nth(1)) {
                announce(&format!("https://{}", name.trim_end_matches('.')));
            }
            let verb = if c.mode == "2" { "serve" } else { "funnel" };
            Some(logged("tailscale").args([verb, &port]).spawn()?)
        }
        "4" => {
            let mut child = logged("cloudflared").args(["tunnel", "--url", &local])
                .stderr(Stdio::piped()).spawn()?;
            let output = BufReader::new(child.stderr.take().ok_or("no cloudflared output")?);
            thread::spawn(move || {
                for line in output.lines().map_while(Result::ok) {
                    log(&line);
                    if line.contains(".trycloudflare.com") {
                        if let Some(url) = line.split_whitespace().find(|w| w.starts_with("https://")) {
                            announce(url);
                        }
                    }
                }
            });
            Some(child)
        }
        "5" => {
            announce(&format!("https://{}", c.host));
            status(format!("In Cloudflare, point the hostname at {local}"));
            Some(logged("cloudflared").args(["tunnel", "run"])
                .env("TUNNEL_TOKEN", &c.token).spawn()?)
        }
        "6" => {
            // Also accept the whole rtmp://.../live/KEY address pasted into the key box.
            let key = c.cdn_key.trim().trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
            let name = c.cdn_name.trim();
            if key.is_empty() || name.is_empty() { return Err("Enter your VRCDN stream key and stream name".into()); }
            log("Connecting to rtmp://ingest.vrcdn.live/live");
            let input = format!("udp://127.0.0.1:{port}?fifo_size=1000000&overrun_nonfatal=1");
            let mut child = cmd("ffmpeg").args(["-loglevel", "warning", "-nostats", "-progress", "pipe:2", "-i", &input,
                    "-c", "copy", "-f", "flv", &format!("rtmp://ingest.vrcdn.live/live/{key}")])
                .stderr(Stdio::piped()).spawn()?;
            let output = BufReader::new(child.stderr.take().ok_or("no FFmpeg output")?);
            // FFmpeg errors can include the address, so hide the key before logging.
            thread::spawn(move || {
                let mut sending = false;
                for line in output.lines().map_while(Result::ok) {
                    if let Some(size) = line.strip_prefix("total_size=") {
                        if !sending && size.parse::<u64>().is_ok_and(|n| n > 100_000) {
                            sending = true;
                            status("LIVE, sending to VRCDN");
                        }
                    } else if line.split_once('=').map_or(true, |(k, _)| k.contains(' ')) {
                        log(&line.replace(&key, "<stream key>")); // skip the other progress lines
                    }
                }
            });
            *URL.lock().unwrap() = format!("rtspt://stream.vrcdn.live/live/{name}\nhttps://stream.vrcdn.live/live/{name}.live.ts");
            Some(child)
        }
        _ => {
            announce(&format!("http://127.0.0.1:{port}"));
            None
        }
    };
    Ok(child)
}

// Capture the app and feed ffmpeg. Loopback sends nothing while the app is quiet,
// so gaps are filled with silence to keep the stream alive.
fn pump(pid: u32, ffmpeg: &mut Child, config: &Config, tunnel: &mut Option<Child>) -> Res<bool> { // true = restart FFmpeg
    let mut online = false;
    let mut pending: Option<((String, [Style; 5]), Instant)> = None;
    let mut pipe = ffmpeg.stdin.take().ok_or("no ffmpeg input")?;
    initialize_mta().ok()?;
    let format = WaveFormat::new(32, 32, &SampleType::Float, 48000, 2, None);
    let mut client = AudioClient::new_application_loopback_client(pid, true)?;
    client.initialize_client(&format, &Direction::Capture,
        &StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 2_000_000 })?;
    let event = client.set_get_eventhandle()?;
    let capture = client.get_audiocaptureclient()?;
    client.start_stream()?;

    // Write on a separate thread so a busy FFmpeg never delays capture.
    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    thread::spawn(move || {
        for chunk in rx {
            if pipe.write_all(&chunk).is_err() { break; }
        }
    });

    let mut queue = VecDeque::new();
    let (start, mut frames) = (Instant::now(), 0u64);
    let (mut checked, mut shown) = (Instant::now(), (usize::MAX, String::new()));
    while !STOP.load(SeqCst) {
        if checked.elapsed() >= Duration::from_millis(200) {
            checked = Instant::now();
            let wanted = LIVE.load(SeqCst);
            if wanted && !online {
                URL.lock().unwrap().clear();
                match start_tunnel(config) {
                    Ok(t) => { *tunnel = t; online = true; status("LIVE"); }
                    Err(e) => { LIVE.store(false, SeqCst); status(format!("Could not go live: {e}")); }
                }
            } else if !wanted && online {
                if let Some(mut t) = tunnel.take() { let _ = t.kill(); }
                online = false;
                status("Previewing (not live)");
            }
            if online && tunnel.as_mut().is_some_and(|t| !matches!(t.try_wait(), Ok(None))) {
                *tunnel = None;
                online = false;
                LIVE.store(false, SeqCst);
                status("The connection stopped, so you are off air. Open the log");
            }
            let notice = NOTICE.lock().unwrap().clone();
            if let Some(c) = notice {
                // Wait until the change settles, e.g. while dragging in the color picker.
                let look = (c.retro.clone(), c.styles.clone());
                if online || wanted || look == (config.retro.clone(), config.styles.clone()) {
                    pending = None;
                } else if pending.as_ref().map(|p| &p.0) != Some(&look) {
                    pending = Some((look, Instant::now()));
                } else if pending.as_ref().is_some_and(|p| p.1.elapsed() >= Duration::from_millis(700)) {
                    return Ok(true);
                }
                let text = message(&c);
                if text != shown && write_message(&c).is_ok() { shown = text; }
            }
        }
        let _ = event.wait_for_event(20); // a timeout just means silence
        while capture.get_next_packet_size()?.unwrap_or(0) > 0 {
            capture.read_from_device_to_deque(&mut queue)?;
        }
        let whole = queue.len() / 8 * 8; // 8 bytes per stereo frame
        let mut chunk: Vec<u8> = queue.drain(..whole).collect();
        frames += (whole / 8) as u64;
        let due = (start.elapsed().as_secs_f64() * 48000.0) as u64;
        if due > frames + 9600 {
            let gap = due - 9600 - frames;
            chunk.resize(chunk.len() + gap as usize * 8, 0);
            frames += gap;
        }
        {
            let mut audio = viz::AUDIO.lock().unwrap();
            for b in chunk.chunks_exact(8) {
                audio.push_back([f32::from_le_bytes([b[0], b[1], b[2], b[3]]), f32::from_le_bytes([b[4], b[5], b[6], b[7]])]);
            }
            let extra = audio.len().saturating_sub(2048);
            audio.drain(..extra);
        }
        tx.send(chunk).map_err(|_| "ffmpeg stopped (open the log)")?;
    }
    Ok(false)
}

// The server thread lives as long as the program, so it is only started once per port.
fn stream(c: Config) -> Res<()> {
    if !installed("ffmpeg", "-version") { return Err("FFmpeg is missing: press Download tools".into()); }
    let pid = find_pid(&c.app)?;

    let dir: PathBuf = stream_dir(c.port);
    let ip = if c.mode == "1" { "0.0.0.0" } else { "127.0.0.1" };
    static SERVING: Mutex<Vec<(u16, &str)>> = Mutex::new(Vec::new());
    let mut serving = SERVING.lock().unwrap();
    if !serving.contains(&(c.port, ip)) {
    let listener = TcpListener::bind((ip, c.port))?; // also stops a second copy on this port
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir)?;
    let served = dir.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let dir = served.clone();
            thread::spawn(move || { let _ = serve(stream, &dir); });
        }
    });
    serving.push((c.port, ip));
    }
    drop(serving);

    let mut c = c;
    let mut tunnel = None;
    let result = loop {
        let mut ffmpeg = match start_ffmpeg(&c, &dir) { Ok(f) => f, Err(e) => break Err(e) };
        status(if LIVE.load(SeqCst) { "LIVE" } else { "Previewing (not live)" });
        let outcome = pump(pid, &mut ffmpeg, &c, &mut tunnel);
        let _ = ffmpeg.kill();
        let _ = ffmpeg.wait();
        match outcome {
            Ok(true) => if let Some(new) = NOTICE.lock().unwrap().clone() { c = new; },
            other => break other.map(|_| ()),
        }
    };
    LIVE.store(false, SeqCst);
    if let Some(t) = tunnel.as_mut() { let _ = t.kill(); }
    result
}

// Uses curl and tar, both included with Windows 10 and 11.
fn run_tool(name: &str, args: &[&str]) -> Res<()> {
    if logged(name).args(args).status()?.success() { Ok(()) } else { Err(format!("{name} failed").into()) }
}

fn download() -> Res<()> {
    let exe = env::current_exe()?;
    let dir = exe.parent().ok_or("no program folder")?;
    let path = |f: &str| dir.join(f).to_string_lossy().into_owned();
    if !installed("cloudflared", "version") {
        status("Downloading cloudflared...");
        let part = path("cloudflared.part");
        run_tool("curl", &["-fsSL", "-o", &part,
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-windows-amd64.exe"])?;
        fs::rename(part, path("cloudflared.exe"))?;
    }
    if !installed("ffmpeg", "-version") {
        status("Downloading FFmpeg (large, this can take a few minutes)...");
        let zip = path("ffmpeg.zip");
        run_tool("curl", &["-fsSL", "-o", &zip, "https://www.gyan.dev/ffmpeg/builds/ffmpeg-release-essentials.zip"])?;
        run_tool("tar", &["-xf", &zip, "-C", &path(""), "--strip-components", "2", "*/bin/ffmpeg.exe"])?;
        fs::remove_file(zip)?;
    }
    Ok(())
}

const STYLES: [(&str, &str); 5] = [("bars", "Spectrum bars"), ("wave", "Oscilloscope"),
    ("scope", "Vectorscope"), ("spectrum", "Fire spectrogram"), ("off", "Off")];

const MODES: [(&str, &str); 6] = [("1", "Local / LAN"), ("2", "Tailscale (tailnet only)"),
    ("3", "Tailscale Funnel (public)"), ("4", "Cloudflare quick tunnel"), ("5", "Cloudflare named tunnel"),
    ("6", "VRCDN (your own account)")];

struct App { c: Config, apps: Vec<String>, job: Option<thread::JoinHandle<()>>, streaming: bool, preview: Option<egui::TextureHandle>, saved: Config, tab: usize }

fn list_apps() -> Vec<String> {
    powershell("Get-Process | ?{$_.MainWindowTitle} | %{$_.ProcessName + '.exe'} | sort -Unique")
        .map(|s| s.lines().map(str::to_string).collect()).unwrap_or_default()
}

impl App {
    // Only writes after a change in the app, so hand edits aren't overwritten needlessly.
    fn save_changes(&mut self) -> Res<()> {
        if self.c != self.saved {
            save(&self.c)?;
            self.saved = self.c.clone();
        }
        Ok(())
    }

    fn spawn(&mut self, work: impl FnOnce() -> Res<()> + Send + 'static, done: &'static str) {
        STOP.store(false, SeqCst);
        LIVE.store(false, SeqCst);
        self.job = Some(thread::spawn(move || match work() {
            Ok(()) => status(done),
            Err(e) => status(format!("Error: {e}")),
        }));
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let busy = self.job.as_ref().is_some_and(|j| !j.is_finished());
        let live = busy && self.streaming;
        egui::SidePanel::left("settings").exact_width(430.0).show(ctx, |ui| egui::ScrollArea::vertical().show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 8.0;
            ui.spacing_mut().text_edit_width = 210.0;
            ui.separator();
            let label = if live { "Stop preview" } else { "Start preview" };
            let button = egui::Button::new(egui::RichText::new(label).size(18.0)).min_size(egui::vec2(ui.available_width(), 40.0));
            if ui.add_enabled(live || !busy, button).clicked() {
                if live {
                    STOP.store(true, SeqCst);
                } else {
                    self.c.image = self.c.image.trim().trim_matches('"').to_string();
                    URL.lock().unwrap().clear();
                    *PREVIEW.lock().unwrap() = None;
                    self.preview = None;
                    match self.save_changes() {
                        Ok(()) => {
                            let c = self.c.clone();
                            status("Starting...");
                            self.streaming = true;
                            self.spawn(move || stream(c), "Stopped");
                        }
                        Err(e) => status(format!("Could not save: {e}")),
                    }
                }
            }
            ui.label(STATUS.lock().unwrap().as_str());
            ui.separator();
            ui.horizontal(|ui| {
                for (n, name) in ["Setup", "Messages", "Visuals", "Advanced", "About"].iter().enumerate() {
                    ui.selectable_value(&mut self.tab, n, *name);
                }
            });
            ui.separator();
            match self.tab {
                0 => { ui.add_enabled_ui(!busy, |ui| {
                ui.heading("1. What to stream");
                ui.horizontal(|ui| {
                    ui.text_edit_singleline(&mut self.c.app).on_hover_text("Program name, e.g. spotify.exe");
                    ui.menu_button("Choose app", |ui| {
                        if self.apps.is_empty() { ui.label("No open apps found"); }
                        for a in &self.apps {
                            if ui.button(a).clicked() { self.c.app = a.clone(); ui.close_menu(); }
                        }
                    });
                    if ui.button("Refresh").clicked() { self.apps = list_apps(); }
                });
                ui.heading("2. How it looks");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.c.image).hint_text("Black background"));
                    if ui.button("Browse...").clicked() {
                        let picked = rfd::FileDialog::new()
                            .add_filter("Image, GIF or video", &["png", "jpg", "jpeg", "bmp", "gif", "mp4", "webm", "mkv", "mov"])
                            .pick_file();
                        if let Some(p) = picked { self.c.image = p.display().to_string(); }
                    }
                    if ui.button("Clear").clicked() { self.c.image.clear(); }
                });
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.c.logo).hint_text("No logo"));
                    if ui.button("Logo...").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("Image", &["png", "jpg", "jpeg"]).pick_file() {
                            self.c.logo = p.display().to_string();
                        }
                    }
                    if ui.button("Remove").clicked() { self.c.logo.clear(); }
                });
                ui.heading("3. Who can watch");
                for (id, name) in MODES { ui.radio_value(&mut self.c.mode, id.to_string(), name); }
                if self.c.mode == "6" {
                    ui.label("VRCDN stream key");
                    ui.add(egui::TextEdit::singleline(&mut self.c.cdn_key).password(true));
                    ui.label("VRCDN stream name (the last part of your viewer link)");
                    ui.text_edit_singleline(&mut self.c.cdn_name);
                }
                if self.c.mode == "5" {
                    ui.label("Tunnel token");
                    ui.add(egui::TextEdit::singleline(&mut self.c.token).password(true));
                    ui.label("Public hostname");
                    ui.text_edit_singleline(&mut self.c.host);
                }
                }); }
                1 => {
            ui.heading("On-screen message (live)");
            ui.radio_value(&mut self.c.selected, 0, "None");
            let off_air = !LIVE.load(SeqCst);
            for i in 0..5 {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.c.selected, i + 1, "");
                    ui.add(egui::TextEdit::multiline(&mut self.c.messages[i]).char_limit(120).desired_rows(1).desired_width(320.0));
                });
                let st = &mut self.c.styles[i];
                ui.add_enabled_ui(off_air, |ui| ui.horizontal(|ui| {
                    ui.add_space(30.0);
                    ui.color_edit_button_srgb(&mut st.color);
                    egui::ComboBox::from_id_salt(i).selected_text(FONTS[st.font].0).show_ui(ui, |ui| {
                        for (n, (name, _)) in FONTS.iter().enumerate() { ui.selectable_value(&mut st.font, n, *name); }
                    });
                    ui.add(egui::DragValue::new(&mut st.size).range(20..=120).prefix("Size "));
                }));
            }
            ui.add(egui::Slider::new(&mut self.c.minutes, 1..=60).text("minutes"));
            ui.horizontal(|ui| {
                let left = seconds_left();
                if ui.button(if left.is_some() { "Stop timer" } else { "Start timer" }).clicked() {
                    *TIMER.lock().unwrap() = match left {
                        Some(_) => None,
                        None => Some(Instant::now() + Duration::from_secs(self.c.minutes as u64 * 60)),
                    };
                }
                if let Some(secs) = left { ui.monospace(clock(secs)); }
            });
            let name = |n: usize| if n == 0 { "No message".to_string() } else { format!("Message {n}") };
            egui::ComboBox::from_label("When the timer ends").selected_text(name(self.c.after)).show_ui(ui, |ui| {
                for n in 0..=5 { ui.selectable_value(&mut self.c.after, n, name(n)); }
            });
                        ui.separator();
                }
                2 => {
            ui.add_enabled_ui(!LIVE.load(SeqCst), |ui| {
                egui::ComboBox::from_label("Retro filter (4:3)").selected_text(self.c.retro.to_uppercase()).show_ui(ui, |ui| {
                    for id in ["off", "crt", "vhs"] { ui.selectable_value(&mut self.c.retro, id.to_string(), id.to_uppercase()); }
                });
            });
            ui.separator();
            ui.heading("Visualizer (live)");
            let look = &mut self.c.look;
            let style = STYLES.iter().find(|s| s.0 == look.style).map_or("", |s| s.1);
            egui::ComboBox::from_label("Style").selected_text(style).show_ui(ui, |ui| {
                for (id, name) in STYLES { ui.selectable_value(&mut look.style, id.to_string(), name); }
            });
            ui.add(egui::Slider::new(&mut look.gain, 0.25..=6.0).logarithmic(true).text("Sensitivity"));
            ui.add(egui::Slider::new(&mut look.opacity, 0.1..=1.0).text("Opacity"));
            ui.add(egui::Slider::new(&mut look.dim, 0.0..=1.0).text("Darken background"));
            ui.checkbox(&mut look.fill, "Full height");
            ui.horizontal(|ui| {
                if ui.button("Random colors").clicked() {
                    look.seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.subsec_nanos());
                }
                ui.checkbox(&mut look.cycle, "Slowly cycle colors");
            });
                            }
                3 => {
                    ui.add_enabled_ui(!busy, |ui| {
                        ui.add(egui::DragValue::new(&mut self.c.port).prefix("Port "));
                        if ui.button("Download tools").clicked() {
                            self.streaming = false;
                            self.spawn(download, "Tools ready");
                        }
                    });
            ui.separator();
            ui.label(format!("Version {}  {}", update::VERSION, update::MESSAGE.lock().unwrap()));
            ui.checkbox(&mut self.c.auto_update, "Install updates automatically");
            ui.horizontal(|ui| {
                if ui.button("Check for updates").clicked() { update::check(false); }
                let found = update::FOUND.lock().unwrap().is_some();
                if found && ui.button("Install update").clicked() { update::check(true); }
            });
            if ui.button("Open log").clicked() {
                if let Some((path, _)) = LOG.get() { let _ = Command::new("notepad").arg(path).spawn(); }
            }
                }
                _ => {
                    ui.heading(format!("VRCast {}", update::VERSION));
                    ui.label("Streams one app’s audio, with a background and visualizer, to VRChat video players.");
                    ui.add_space(8.0);
                    let home = "https://github.com/404-Fox-Not-Found/VRCast";
                    ui.hyperlink_to("Project page on GitHub", home);
                    ui.hyperlink_to("Download the latest release", format!("{home}/releases/latest"));
                    ui.hyperlink_to("Report a problem", format!("{home}/issues"));
                    ui.add_space(8.0);
                    ui.label("Released under the MIT License.");
                    ui.label("Uses FFmpeg, cloudflared and Tailscale, which have their own licenses.");
                }
            }
            // Runs whichever tab is open.
            *NOTICE.lock().unwrap() = Some(self.c.clone());
            *viz::LOOK.lock().unwrap() = Some(self.c.look.clone());
        }));
        egui::CentralPanel::default().show(ctx, |ui| {
            let on_air = LIVE.load(SeqCst);
            let text = egui::RichText::new(if on_air { "End live" } else { "Go live" }).size(18.0);
            let mut button = egui::Button::new(text).min_size(egui::vec2(ui.available_width(), 40.0));
            if on_air { button = button.fill(egui::Color32::DARK_RED); }
            if ui.add_enabled(live, button).clicked() { LIVE.store(!on_air, SeqCst); }
            if !live {
                ui.label("Press Start preview first. Nobody can watch until you go live.");
                return;
            }
            let url = URL.lock().unwrap().clone();
            if on_air && !url.is_empty() {
                for link in url.lines() {
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Copy link").clicked() { ui.output_mut(|o| o.copied_text = link.to_string()); }
                        let device = if link.starts_with("rtspt") { "PC: " } else if link.ends_with(".live.ts") { "Quest: " } else { "" };
                        ui.monospace(format!("{device}{link}"));
                    });
                }
            }
            if let Some(rgb) = PREVIEW.lock().unwrap().take() {
                let image = egui::ColorImage::from_rgb([640, 360], &rgb);
                match &mut self.preview {
                    Some(texture) => texture.set(image, Default::default()),
                    None => self.preview = Some(ui.ctx().load_texture("preview", image, Default::default())),
                }
            }
            if let Some(texture) = &self.preview {
                // Largest 16:9 box that fits the space left.
                let room = ui.available_size();
                let width = room.x.min(room.y * 16.0 / 9.0);
                ui.add(egui::Image::new(texture).fit_to_exact_size(egui::vec2(width, width * 9.0 / 16.0)));
            }
        });
        ctx.request_repaint_after(Duration::from_millis(50));
    }

    // Don't leave ffmpeg or a tunnel running after the window closes.
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if let Err(e) = self.save_changes() { log(&format!("Could not save settings: {e}")); }
        STOP.store(true, SeqCst);
        if self.streaming { if let Some(j) = self.job.take() { let _ = j.join(); } }
    }
}

fn main() {
    let result = start_log().and_then(|_| run_app());
    if let Err(e) = result { log(&format!("Error: {e}")); }
}

fn run_app() -> Res<()> {
    let c = load()?;
    let saved = c.clone();
    update::cleanup();
    update::check(c.auto_update);
    let app = App { c, apps: list_apps(), job: None, streaming: false, preview: None, saved, tab: 0 };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([1100.0, 720.0]).with_min_inner_size([900.0, 600.0]).with_maximized(true),
        ..Default::default()
    };
    eframe::run_native("vrcast", options, Box::new(|_| Ok(Box::new(app))))?;
    Ok(())
}
