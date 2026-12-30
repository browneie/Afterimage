use anyhow::{Context, Result, bail};
use std::{
    io::Read,
    process::{Child, Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::Duration,
};

/// Runs another program without a window and gives what it printed. `heard` gets its output as it comes, `wait` is called while it
/// works. When it's stopped, or this program ends, everything it started goes too.
pub fn run(command: &mut Command, stop: &AtomicBool, heard: impl Fn(&str) + Sync, wait: impl Fn()) -> Result<String> {
    if stop.load(Relaxed) {
        bail!("Stopped");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let name = std::path::Path::new(command.get_program()).file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().with_context(|| format!("Couldn't start {name}"))?;
    let group = Group::of(&child);
    let (out, err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (printed, said) = (Mutex::new(Vec::new()), Mutex::new(Vec::new()));
    let read = |mut from: Box<dyn Read + Send>, to: &Mutex<Vec<u8>>| {
        let mut piece = [0; 1024];
        while let Ok(n @ 1..) = from.read(&mut piece) {
            heard(&String::from_utf8_lossy(&piece[..n]));
            let mut all = to.lock().unwrap();
            all.extend(&piece[..n]);
            // A tool that never stops talking shouldn't fill the memory.
            if all.len() > 4 << 20 {
                all.drain(..2 << 20);
            }
        }
    };
    let status = std::thread::scope(|s| {
        s.spawn(|| read(Box::new(out), &printed));
        s.spawn(|| read(Box::new(err), &said));
        let status = loop {
            match child.try_wait() {
                Ok(None) if !stop.load(Relaxed) => {}
                other => break other,
            }
            wait();
            std::thread::sleep(Duration::from_millis(50));
        };
        // Also ends helpers that would keep the output open.
        group.end(&mut child);
        status
    })?;
    let text = |b: Mutex<Vec<u8>>| String::from_utf8_lossy(&b.into_inner().unwrap()).into_owned();
    match status {
        None => bail!("Stopped"),
        Some(s) if s.success() => Ok(text(printed)),
        Some(s) => {
            let both = text(said) + &text(printed);
            let why = both.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("it didn't say why").chars().take(300).collect::<String>();
            bail!("{name} ended with {}: {why}", s.code().unwrap_or(-1))
        }
    }
}

/// The program and everything it starts.
#[cfg(windows)]
struct Group(Option<windows::core::Owned<windows::Win32::Foundation::HANDLE>>);

#[cfg(windows)]
impl Group {
    fn of(child: &Child) -> Self {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::{Foundation::HANDLE, System::JobObjects::*};
        let made = || unsafe {
            let job = windows::core::Owned::new(CreateJobObjectW(None, None)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(*job, JobObjectExtendedLimitInformation, &raw const limits as _, size_of_val(&limits) as u32)?;
            AssignProcessToJobObject(*job, HANDLE(child.as_raw_handle()))?;
            windows::core::Result::Ok(job)
        };
        Self(made().ok())
    }

    fn end(self, child: &mut Child) {
        // Closing it ends all that's left.
        drop(self.0);
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(not(windows))]
struct Group;

#[cfg(not(windows))]
impl Group {
    fn of(_: &Child) -> Self {
        Self
    }

    fn end(self, child: &mut Child) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Instant;

    fn sh(text: &str, stop: &AtomicBool) -> Result<String> {
        run(Command::new("sh").args(["-c", text]), stop, |_| (), || ())
    }

    #[test]
    fn tools_answer_fail_and_stop() {
        let go = AtomicBool::new(false);
        assert_eq!(sh("echo hello; echo quiet >&2", &go).unwrap(), "hello\n");
        assert_eq!(sh("echo first >&2; echo last reason >&2; exit 3", &go).unwrap_err().to_string(), "sh ended with 3: last reason");
        assert!(run(&mut Command::new("/no/such/tool"), &go, |_| (), || ()).is_err());
        let started = Instant::now();
        let stopped = run(Command::new("sleep").arg("20"), &go, |_| (), || go.store(true, Relaxed));
        assert!(stopped.is_err() && started.elapsed() < Duration::from_secs(2));
    }
}
