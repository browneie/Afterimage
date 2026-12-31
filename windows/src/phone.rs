use crate::{
    blur::Preset,
    clips,
    inputs::Place,
    logic::{self, Export, Format, GIF_SECONDS, Item, QUALITY_STEPS},
    mp4::Clip,
    queue::{self, QUEUE},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};

pub const PORT: u16 = 47_821;
/// More phones and requests than this at once are turned away.
const MOST: usize = 32;
const PAGE: &[u8] = include_bytes!("phone.html");

type Save = dyn Fn(&Path, f64, f64, &Export, &Path, &(dyn Fn(f64) + Sync), &AtomicBool) -> Result<f64> + Send + Sync;

/// What the page needs from the rest of the program.
pub struct Work {
    /// A small PNG of a clip.
    pub thumb: Box<dyn Fn(&Path) -> Option<Vec<u8>> + Send + Sync>,
    pub save: Box<Save>,
    /// The presets to blur with. None when blur isn't installed.
    pub blur: Box<dyn Fn() -> Vec<Preset> + Send + Sync>,
    /// There's a new clip.
    pub saved: Box<dyn Fn() + Send + Sync>,
}

/// A page of the clips for a phone on the same Wi-Fi. Its address holds a random key, it only sends files the overlay lists, and
/// all it can change is adding new clips.
pub struct Server {
    pub address: String,
    at: SocketAddr,
    everyone: bool,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    /// `everyone`: phones too, not only this PC.
    pub fn start(key: &str, root: PathBuf, everyone: bool, port: u16, work: Work) -> Result<Self> {
        let ip = if everyone { local_ip().context("Connect this PC to your Wi-Fi first.")? } else { Ipv4Addr::LOCALHOST.into() };
        let listen: IpAddr = if everyone { Ipv4Addr::UNSPECIFIED.into() } else { ip };
        let listener = TcpListener::bind((listen, port)).context("Another program may be using the phone page's port")?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let site = Arc::new(Site { key: key.into(), root, work, thumbs: Mutex::default(), job: Mutex::default() });
        let (stopped, busy) = (stop.clone(), Arc::new(AtomicUsize::new(0)));
        let thread = std::thread::spawn(move || {
            for phone in listener.incoming() {
                if stopped.load(Relaxed) {
                    return;
                }
                let Ok(mut phone) = phone else {
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                };
                if busy.load(Relaxed) >= MOST {
                    continue;
                }
                busy.fetch_add(1, Relaxed);
                let (site, busy, stopped) = (site.clone(), busy.clone(), stopped.clone());
                std::thread::spawn(move || {
                    // Phones go away in the middle all the time; the page asks again.
                    let _ = serve(&mut phone, &site, &stopped);
                    busy.fetch_sub(1, Relaxed);
                });
            }
        });
        Ok(Self { address: format!("http://{ip}:{port}/{key}/"), at: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port), everyone, stop, thread: Some(thread) })
    }

    /// False once this PC is on another network, where its address is a different one.
    pub fn reachable(&self) -> bool {
        !self.everyone || local_ip().is_some_and(|ip| self.address.starts_with(&format!("http://{ip}:")))
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        // Ends its wait for the next phone.
        let woken = TcpStream::connect_timeout(&self.at, Duration::from_millis(500));
        // The port is free again after this.
        if let (Ok(_), Some(t)) = (woken, self.thread.take()) {
            let _ = t.join();
        }
    }
}

/// This PC's address on the network that leads to the internet. Nothing is sent: Windows only picks the way it would go.
// shortcut: with a VPN on this can be the VPN's address, which a phone can't reach. Go through the adapters when someone runs into it.
fn local_ip() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    s.local_addr().ok().map(|a| a.ip()).filter(|a| !a.is_unspecified() && !a.is_loopback())
}

/// One request and its answer; the connection closes after it.
fn serve(net: &mut TcpStream, site: &Arc<Site>, stop: &AtomicBool) -> Result<()> {
    net.set_read_timeout(Some(Duration::from_secs(5)))?;
    net.set_write_timeout(Some(Duration::from_secs(20)))?;
    let (mut head, mut piece, started) = (Vec::new(), [0; 2048], Instant::now());
    let end = loop {
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        ensure!(head.len() < 16_384 && started.elapsed() < Duration::from_secs(10), "no request came");
        let n = net.read(&mut piece)?;
        ensure!(n > 0, "the phone went away");
        head.extend(&piece[..n]);
    };
    let text = String::from_utf8_lossy(&head[..end]).into_owned();
    let mut lines = text.split("\r\n");
    let first: Vec<_> = lines.next().unwrap_or_default().split(' ').collect();
    let [method @ ("GET" | "HEAD" | "POST"), target, _] = first[..] else {
        return send(net, "405 Method Not Allowed", "Content-Length: 0\r\n");
    };
    // Only a POST changes anything, so nothing is saved by a phone that loads a link ahead of time.
    let reply = if method == "POST" { site.post(target) } else { site.answer(target) };
    match reply {
        None => send(net, "404 Not Found", "Content-Length: 0\r\n"),
        Some(Reply::Data(data, kind)) => data_reply(net, "200 OK", &data, kind, method == "HEAD"),
        Some(Reply::Problem(text)) => data_reply(net, "409 Conflict", text.as_bytes(), "text/plain; charset=utf-8", false),
        Some(Reply::File(path, download)) => {
            let mut file = File::open(&path)?;
            let size = file.metadata()?.len();
            let asked = lines.find_map(|l| l.split_once(':').filter(|h| h.0.eq_ignore_ascii_case("range")).map(|h| h.1.trim()));
            let part = asked.map(|a| range(a, size));
            if part == Some(None) {
                return send(net, "416 Range Not Satisfiable", &format!("Content-Range: bytes */{size}\r\nContent-Length: 0\r\n"));
            }
            let (from, to) = part.flatten().unwrap_or((0, size));
            let kind = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png")) { "image/png" } else { "video/mp4" };
            let mut headers = format!("Content-Type: {kind}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n", to - from);
            if download {
                headers += "Content-Disposition: attachment\r\n";
            }
            if part.is_some() {
                headers += &format!("Content-Range: bytes {from}-{}/{size}\r\n", to - 1);
            }
            send(net, if part.is_some() { "206 Partial Content" } else { "200 OK" }, &headers)?;
            if method == "HEAD" {
                return Ok(());
            }
            file.seek(SeekFrom::Start(from))?;
            let (mut left, mut chunk) = (to - from, vec![0; 262_144]);
            while left > 0 && !stop.load(Relaxed) {
                let most = left.min(chunk.len() as u64) as usize;
                let n = file.read(&mut chunk[..most])?;
                ensure!(n > 0, "the clip got shorter");
                net.write_all(&chunk[..n])?;
                left -= n as u64;
            }
            Ok(())
        }
    }
}

fn send(net: &mut TcpStream, status: &str, headers: &str) -> Result<()> {
    let same = "Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n";
    Ok(net.write_all(format!("HTTP/1.1 {status}\r\n{headers}{same}").as_bytes())?)
}

fn data_reply(net: &mut TcpStream, status: &str, data: &[u8], kind: &str, head_only: bool) -> Result<()> {
    send(net, status, &format!("Content-Type: {kind}\r\nContent-Length: {}\r\n", data.len()))?;
    if !head_only {
        net.write_all(data)?;
    }
    Ok(())
}

/// "bytes=100-199", "bytes=100-" or "bytes=-100", as from and one past the end.
fn range(text: &str, size: u64) -> Option<(u64, u64)> {
    let (from, to) = text.strip_prefix("bytes=")?.split_once('-')?;
    if from.is_empty() {
        let tail: u64 = to.parse().ok().filter(|t| *t > 0)?;
        return (size > 0).then(|| (size - tail.min(size), size));
    }
    let from: u64 = from.parse().ok().filter(|f| *f < size)?;
    let to = if to.is_empty() { size - 1 } else { to.parse::<u64>().ok()?.min(size - 1) };
    (to >= from).then_some((from, to + 1))
}

/// What "%20" and the like stand for. None when it isn't text.
fn decode(text: &str) -> Option<String> {
    let (mut out, mut bytes) = (Vec::new(), text.bytes());
    while let Some(b) = bytes.next() {
        out.push(if b == b'%' {
            let digit = |b: Option<u8>| (b? as char).to_digit(16);
            (digit(bytes.next())? * 16 + digit(bytes.next())?) as u8
        } else {
            b
        });
    }
    String::from_utf8(out).ok()
}

enum Reply {
    Data(Vec<u8>, &'static str),
    /// Also whether the phone should keep it.
    File(PathBuf, bool),
    Problem(String),
}

/// What a phone is having saved. It goes on when the phone locks or leaves, and the page asks how far it is.
struct Job {
    id: String,
    work: Arc<queue::Job>,
    can_stop: bool,
    /// The new clip's name, or what went wrong.
    done: Mutex<Option<Result<String, String>>>,
}

impl Job {
    fn state(&self) -> Reply {
        let doing = if QUEUE.waits(&self.work) { "Waiting for another clip" } else { &self.work.doing };
        let done = self.done.lock().unwrap();
        let (file, problem) = (done.as_ref().and_then(|d| d.as_ref().ok()), done.as_ref().and_then(|d| d.as_ref().err()));
        let progress = self.work.percent.load(Relaxed) as f64 / 100.0;
        Reply::Data(
            json!({ "id": self.id, "doing": doing, "progress": progress, "canStop": self.can_stop, "file": file, "listed": file.is_some_and(|f| f.ends_with(".mp4")), "problem": problem })
                .to_string()
                .into_bytes(),
            "application/json",
        )
    }
}

struct Site {
    key: String,
    root: PathBuf,
    work: Work,
    thumbs: Mutex<HashMap<PathBuf, Vec<u8>>>,
    /// The latest one, kept once it's done so the phone still hears how it went.
    job: Mutex<Option<Arc<Job>>>,
}

fn problem(text: &str) -> Option<Reply> {
    Some(Reply::Problem(text.into()))
}

impl Site {
    /// "/key/page/name?query" in pieces, or None when the key is wrong.
    fn read<'a>(&self, target: &'a str) -> Option<(Vec<&'a str>, &'a str)> {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let path: Vec<_> = path.split('/').collect();
        let same = path.len() >= 3 && path[0].is_empty() && path[1].len() == self.key.len();
        // Takes equally long for every wrong key, so it can't be guessed a letter at a time.
        let right = same && path[1].bytes().zip(self.key.bytes()).fold(0, |d, (a, b)| d | (a ^ b)) == 0;
        right.then(|| (path[2..].to_vec(), query))
    }

    fn answer(&self, target: &str) -> Option<Reply> {
        let (path, query) = self.read(target)?;
        let json = |v: Value| Some(Reply::Data(v.to_string().into_bytes(), "application/json"));
        match path[..] {
            [""] => Some(Reply::Data(PAGE.to_vec(), "text/html; charset=utf-8")),
            ["clips"] => json(self.list()?),
            ["thumb", name] => self.thumb(&self.clip(name)?).map(|t| Reply::Data(t, "image/png")),
            ["clip", name] => Some(Reply::File(self.clip(name)?, query == "download")),
            ["options", name] => json(options(&self.video(name)?, &(self.work.blur)())?),
            ["saving", id] => self.find(id).map(|j| j.state()),
            _ => None,
        }
    }

    fn post(self: &Arc<Self>, target: &str) -> Option<Reply> {
        let (path, query) = self.read(target)?;
        match path[..] {
            ["stop", id] => {
                let job = self.find(id)?;
                if job.can_stop {
                    QUEUE.stop(&job.work);
                }
                Some(job.state())
            }
            ["trim", name] => self.trim(self.video(name)?, query),
            _ => None,
        }
    }

    fn find(&self, id: &str) -> Option<Arc<Job>> {
        self.job.lock().unwrap().clone().filter(|j| j.id == id)
    }

    fn trim(self: &Arc<Self>, source: PathBuf, query: &str) -> Option<Reply> {
        let asked: HashMap<_, _> = query.split('&').filter_map(|q| q.split_once('=')).collect();
        let seconds = |name| asked.get(name).and_then(|t| t.parse::<f64>().ok()).filter(|s| s.is_finite() && *s >= 0.0);
        let (Some(from), Some(to)) = (seconds("from"), seconds("to")) else { return problem("Choose a part to keep first.") };
        let Ok(clip) = Clip::open(&source) else { return problem("This clip can't be read.") };
        let to = to.min(clip.seconds());
        if to - from < 0.1 {
            return problem("Choose a longer part of the clip.");
        }
        let knows_keys = clips::note(&source, clips::INPUTS).is_some();
        let Some(how) = wanted(&asked, clip.sounds().len(), (self.work.blur)()).filter(|h| h.keys.is_none() || knows_keys) else {
            return problem("The computer doesn't have that option any more. Go back and open the clip again.");
        };
        let whole = from < 0.05 && to > clip.seconds() - 0.05;
        let mut now = self.job.lock().unwrap();
        if now.as_ref().is_some_and(|j| j.done.lock().unwrap().is_none()) {
            return problem("Another clip is still being saved. Try again in a moment.");
        }
        let job = Arc::new(Job {
            id: new_key().ok()?,
            work: queue::Job::new(&source, how.doing()),
            can_stop: how.slow(),
            done: Mutex::default(),
        });
        *now = Some(job.clone());
        if job.can_stop {
            QUEUE.add(&job.work);
        }
        let (site, phone) = (self.clone(), job.clone());
        std::thread::spawn(move || {
            let work = &phone.work;
            let save = || {
                let path = logic::export_path(&source, &how, whole, |p| p.exists());
                (site.work.save)(&source, from, to, &how, &path, &|p| work.percent.store((p * 100.0) as u32, Relaxed), &work.stop).map(|_| path)
            };
            // A crash in there would leave the phone waiting for good.
            let saved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| if phone.can_stop { QUEUE.run(work, save) } else { save() }));
            let new = saved.as_ref().ok().and_then(|s| s.as_ref().ok()).cloned();
            let saved = match saved {
                Ok(Ok(path)) => Ok(site.name(&path)),
                _ if work.stop.load(Relaxed) => Err("Stopped. Nothing was saved.".into()),
                Ok(Err(e)) => Err(format!("Couldn't save the clip: {e:#}")),
                Err(_) => Err("Couldn't save the clip.".into()),
            };
            if let Some(path) = new {
                let _ = clips::set_note(&path, clips::GAME, clips::note(&source, clips::GAME).as_deref());
                (site.work.saved)();
            }
            *phone.done.lock().unwrap() = Some(saved);
        });
        Some(job.state())
    }

    /// "Minecraft/Replay ….mp4": a clip's name and the folder in the clips folder it's in.
    fn name(&self, path: &Path) -> String {
        path.strip_prefix(&self.root).unwrap_or(path).to_string_lossy().replace('\\', "/")
    }

    /// A file the overlay lists, by that name. Never anything outside the clips folder.
    fn clip(&self, encoded: &str) -> Option<PathBuf> {
        let name = decode(encoded)?;
        let parts: Vec<_> = name.split('/').collect();
        // ':' would reach a drive or a file's hidden notes.
        let odd = |p: &&str| p.is_empty() || p.starts_with('.') || p.contains(|c: char| c.is_control() || r#"<>:"\|?*"#.contains(c));
        if parts.len() > 2 || parts.iter().any(odd) {
            return None;
        }
        let path = parts.iter().fold(self.root.clone(), |p, part| p.join(part));
        let listed = clips::folders(&self.root).ok()?.iter().any(|f| Some(f.as_path()) == path.parent());
        let kind = path.extension()?.to_str()?.to_lowercase();
        // A link could lead anywhere.
        (listed && matches!(kind.as_str(), "mp4" | "png") && std::fs::symlink_metadata(&path).ok()?.is_file()).then_some(path)
    }

    fn video(&self, encoded: &str) -> Option<PathBuf> {
        self.clip(encoded).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("mp4")))
    }

    fn list(&self) -> Option<Value> {
        let one = |i: &Item| {
            let date = i.modified.duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs();
            json!({ "file": self.name(&i.path), "name": i.name, "game": i.game, "date": date, "bytes": i.bytes, "video": i.video,
                "favorite": i.favorite, "copy": false, "seconds": null, "marks": [] })
        };
        Some(logic::list_clips(&self.root).ok()?.iter().map(one).collect())
    }

    fn thumb(&self, path: &Path) -> Option<Vec<u8>> {
        if let Some(t) = self.thumbs.lock().unwrap().get(path) {
            return Some(t.clone());
        }
        let made = (self.work.thumb)(path)?;
        let mut all = self.thumbs.lock().unwrap();
        if all.len() >= 300 {
            all.clear();
        }
        all.insert(path.into(), made.clone());
        Some(made)
    }
}

/// The same choices as in the overlay.
fn options(path: &Path, presets: &[Preset]) -> Option<Value> {
    let clip = Clip::open(path).ok()?;
    let large = logic::uhd_size(clip.config().width, clip.config().height).is_none();
    let formats: Vec<_> = Format::ALL
        .into_iter()
        .filter(|f| f.extension() == "mp4" && (*f != Format::Uhd || !large))
        .map(|f| {
            let about = if f == Format::Uhd { "Enlarge to 4K with sharp pixels, for a better picture on YouTube. Makes a big file." } else { "" };
            json!({ "id": id(f), "label": f.name(), "about": about })
        })
        .collect();
    let words: Vec<_> = [(0, "Smallest")].iter().chain(&QUALITY_STEPS).map(|w| json!({ "at": w.0, "word": w.1.to_lowercase() })).collect();
    let sounds = clip.sounds();
    let usual = logic::usual_sounds(sounds.iter().map(|s| s.0.as_str()));
    let sounds: Vec<_> = sounds.iter().zip(usual).enumerate().map(|(i, (s, on))| json!({ "track": i, "name": s.0, "on": on > 0 })).collect();
    let others = json!([
        { "id": "gif", "label": "GIF", "about": "", "most": GIF_SECONDS, "sound": false },
        { "id": "mp3", "label": "MP3", "about": "", "most": null, "sound": true },
    ]);
    let names: Vec<_> = presets.iter().map(|p| &p.name).collect();
    let blur = names.first().map(|first| json!({ "ready": true, "on": false, "presets": names, "now": first }));
    Some(json!({ "formats": formats, "addons": others, "format": "original", "addon": null, "quality": 65, "words": words, "sounds": sounds, "keys": clips::note(path, clips::INPUTS).is_some(), "blur": blur }))
}

fn id(f: Format) -> &'static str {
    match f {
        Format::Original => "original",
        Format::H264 => "h264",
        Format::Hevc => "hevc",
        Format::Uhd => "uhd",
        Format::Gif => "gif",
        Format::Mp3 => "mp3",
    }
}

/// What a phone asked for, like "format=h264&quality=65&sounds=0,1". None when it isn't something that's offered.
fn wanted(asked: &HashMap<&str, &str>, sounds: usize, presets: Vec<Preset>) -> Option<Export> {
    let mut how = Export { format: Format::Original, quality: 65, sounds: vec![100; sounds], blur: None, keys: None };
    if asked.get("keys") == Some(&"1") {
        how.keys = Some(Place::BottomLeft);
    }
    if let Some(f) = asked.get("format").or(asked.get("addon")) {
        how.format = Format::ALL.into_iter().find(|x| id(*x) == *f)?;
    }
    if let Some(name) = asked.get("blur") {
        let name = decode(name)?;
        how.blur = Some(presets.into_iter().find(|p| p.name == name)?);
    }
    if let Some(q) = asked.get("quality") {
        how.quality = q.parse().ok().filter(|q| *q <= 100)?;
    }
    if let Some(on) = asked.get("sounds") {
        how.sounds.fill(0);
        for n in on.split(',').filter(|n| !n.is_empty()) {
            *how.sounds.get_mut(n.parse::<usize>().ok()?)? = 100;
        }
    }
    for pair in asked.get("volumes").unwrap_or(&"").split(',').filter(|p| !p.is_empty()) {
        let (track, percent) = pair.split_once(':')?;
        let percent = percent.parse().ok().filter(|p| *p <= 200)?;
        let sound = how.sounds.get_mut(track.parse::<usize>().ok()?)?;
        // Those that aren't picked stay out.
        if *sound > 0 {
            *sound = percent;
        }
    }
    Some(how)
}

/// 32 letters and digits nobody can guess.
pub fn new_key() -> Result<String> {
    let mut random = [0u8; 16];
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
        BCryptGenRandom(None, &mut random, BCRYPT_USE_SYSTEM_PREFERRED_RNG).ok()?;
    }
    #[cfg(not(windows))]
    File::open("/dev/urandom")?.read_exact(&mut random)?;
    Ok(random.iter().map(|b| format!("{b:02x}")).collect())
}

/// Asks a server for something, for the tests: its status and what it sent.
pub fn fetch(address: &str, method: &str, what: &str, header: &str) -> Result<(u16, Vec<u8>)> {
    let (host, key) = address.strip_prefix("http://").and_then(|a| a.split_once('/')).context("not an address")?;
    let mut net = TcpStream::connect(host)?;
    net.set_read_timeout(Some(Duration::from_secs(20)))?;
    net.write_all(format!("{method} /{key}{what} HTTP/1.1\r\nHost: {host}\r\n{header}\r\n").as_bytes())?;
    let mut all = Vec::new();
    net.read_to_end(&mut all)?;
    let end = all.windows(4).position(|w| w == b"\r\n\r\n").context("no answer")?;
    let status = String::from_utf8_lossy(&all[..end]).split(' ').nth(1).and_then(|s| s.parse().ok()).context("no status")?;
    Ok((status, all.split_off(end + 4)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{media::Codec, mp4::tests::sample};

    fn work() -> Work {
        Work {
            thumb: Box::new(|_| Some(b"picture".to_vec())),
            blur: Box::new(|| Preset::usual()[..1].to_vec()),
            save: Box::new(|source, from, to, how, path, _, _| Clip::open(source)?.save(None, from, to, &how.sounds, path)),
            saved: Box::new(|| ()),
        }
    }

    fn folder(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("afterimage-test-phone-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn ranges() {
        assert_eq!(range("bytes=100-199", 1000), Some((100, 200)));
        assert_eq!(range("bytes=100-", 1000), Some((100, 1000)));
        assert_eq!(range("bytes=-100", 1000), Some((900, 1000)));
        assert_eq!(range("bytes=-5000", 1000), Some((0, 1000)));
        assert_eq!(range("bytes=0-5000", 1000), Some((0, 1000)));
        for bad in ["bytes=1000-", "bytes=5-2", "bytes=-0", "bytes=", "bytes=0-1,4-5", "items=0-1", "bytes=-1-2"] {
            assert_eq!(range(bad, 1000), None, "{bad}");
        }
        assert_eq!((range("bytes=0-0", 0), range("bytes=-1", 0)), (None, None));
    }

    #[test]
    fn phones_only_reach_listed_clips() {
        let root = folder("names");
        let game = clips::make_folder(&root, Some("Minecraft")).unwrap();
        let other = root.join("Private");
        std::fs::create_dir_all(&other).unwrap();
        for f in [root.join("a b.mp4"), root.join("notes.txt"), root.join(".hidden.mp4"), game.join("c.MP4"), other.join("d.mp4")] {
            std::fs::write(f, "x").unwrap();
        }
        let outside = folder("outside").join("e.mp4");
        std::fs::write(&outside, "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("link.mp4")).unwrap();
        let site = Site { key: "k".into(), root: root.clone(), work: work(), thumbs: Mutex::default(), job: Mutex::default() };
        assert_eq!(site.clip("a%20b.mp4"), Some(root.join("a b.mp4")));
        assert_eq!(site.clip("Minecraft%2Fc.MP4"), Some(game.join("c.MP4")));
        let up = format!("..%2F{}%2Fe.mp4", outside.parent().unwrap().file_name().unwrap().to_str().unwrap());
        for bad in ["notes.txt", ".hidden.mp4", "Private%2Fd.mp4", "link.mp4", "..%2Fe.mp4", &up, "Minecraft%2F..%2Fa%20b.mp4", "Minecraft%5Cc.MP4",
            "a%20b.mp4:rewind.game", "C:%2Fa%20b.mp4", "%2Fa%20b.mp4", "", "%", "%zz", "a%20b.mp4%00", "%FF.mp4"]
        {
            assert_eq!(site.clip(bad), None, "{bad}");
        }
        for target in ["/", "/k", "/kk/clips", "/x/clips", "//clips", "k/clips", "/K/clips"] {
            assert!(site.answer(target).is_none(), "{target}");
        }
        assert!(site.answer("/k/clips").is_some());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(outside.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_phone_can_watch_and_trim() {
        let root = folder("server");
        let clip = root.join("Replay 1.mp4");
        sample(&clip, Codec::H264);
        let size = std::fs::metadata(&clip).unwrap().len() as usize;
        let key = new_key().unwrap();
        assert!(key.len() == 32 && key != new_key().unwrap());
        let server = Server::start(&key, root.clone(), false, 0, work()).unwrap();
        let a = server.address.clone();
        let get = |what: &str| fetch(&a, "GET", what, "").unwrap();
        assert_eq!(get(""), (200, PAGE.to_vec()));
        assert_eq!(fetch(&a.replace(&key, &new_key().unwrap()), "GET", "clips", "").unwrap(), (404, vec![]));
        let names = || -> Vec<String> {
            let list: Value = serde_json::from_slice(&get("clips").1).unwrap();
            list.as_array().unwrap().iter().map(|c| c["file"].as_str().unwrap().into()).collect()
        };
        assert_eq!(names(), ["Replay 1.mp4"]);
        let whole = get("clip/Replay%201.mp4");
        assert_eq!((whole.0, whole.1.len()), (200, size));
        let part = fetch(&a, "GET", "clip/Replay%201.mp4", "Range: bytes=10-19\r\n").unwrap();
        assert_eq!(part, (206, whole.1[10..20].to_vec()));
        assert_eq!(fetch(&a, "GET", "clip/Replay%201.mp4", "range: bytes=999999999-\r\n").unwrap().0, 416);
        assert_eq!(fetch(&a, "HEAD", "clip/Replay%201.mp4", "").unwrap(), (200, vec![]));
        let can: Value = serde_json::from_slice(&get("options/Replay%201.mp4").1).unwrap();
        assert_eq!((can["sounds"][0]["name"].as_str(), can["formats"].as_array().unwrap().len()), (Some("System"), 4));

        let trim = "trim/Replay%201.mp4?from=2.0&to=4.0&format=original&quality=65&sounds=";
        assert_eq!(get(trim).0, 404);
        assert_eq!(fetch(&a, "PUT", trim, "").unwrap().0, 405);
        for bad in ["from=2&to=2", "from=x&to=3", "from=NaN&to=3", "from=1&to=3&format=av1", "from=1&to=3&sounds=9", "from=1&to=3&quality=101", "from=1&to=3&blur=Heavy", "from=1&to=3&keys=1"] {
            assert_eq!(fetch(&a, "POST", &format!("trim/Replay%201.mp4?{bad}"), "").unwrap().0, 409, "{bad}");
        }
        assert_eq!(names().len(), 1);
        let ask = |q: &str| wanted(&q.split('&').filter_map(|q| q.split_once('=')).collect(), 1, Preset::usual());
        assert_eq!(ask("addon=gif&sounds=").map(|h| (h.format, h.sounds)), Some((Format::Gif, vec![0])));
        assert_eq!(ask("sounds=0&volumes=0:150").map(|h| h.sounds), Some(vec![150]));
        assert_eq!(ask("sounds=&volumes=0:150").map(|h| h.sounds), Some(vec![0]));
        assert!(["0:201", "1:50", "0", "0:-1"].iter().all(|v| ask(&format!("volumes={v}")).is_none()));
        assert_eq!(ask("format=hevc&quality=25&blur=Light").and_then(|h| h.blur).map(|p| p.name), Some("Light".into()));
        let (status, state) = fetch(&a, "POST", trim, "").unwrap();
        let mut state: Value = serde_json::from_slice(&state).unwrap();
        assert_eq!(status, 200);
        let started = Instant::now();
        while state["file"].is_null() {
            assert!(state["problem"].is_null() && started.elapsed() < Duration::from_secs(10), "{state}");
            std::thread::sleep(Duration::from_millis(20));
            state = serde_json::from_slice(&get(&format!("saving/{}", state["id"].as_str().unwrap())).1).unwrap();
        }
        assert_eq!(state["file"], "Replay 1 (trimmed, no sound).mp4");
        let new = Clip::open(&root.join("Replay 1 (trimmed, no sound).mp4")).unwrap();
        assert!(new.sounds().is_empty() && (new.seconds() - 2.0).abs() < 0.1, "{}", new.seconds());
        assert_eq!(names().len(), 2);

        let port = server.at.port();
        drop(server);
        assert!(fetch(&a, "GET", "", "").is_err());
        Server::start(&key, root.clone(), false, port, work()).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Serves the page for looking at it in a browser: SERVE=<folder> cargo test look -- --ignored
    #[test]
    #[ignore]
    fn look() {
        let root = PathBuf::from(std::env::var("SERVE").unwrap());
        sample(&root.join("Replay 1.mp4"), Codec::H264);
        std::fs::copy(root.join("Replay 1.mp4"), root.join("Minecraft/Replay 2.mp4")).unwrap();
        let server = Server::start("look", root, false, 47_899, work()).unwrap();
        println!("{}", server.address);
        std::thread::sleep(Duration::from_secs(600));
    }
}
