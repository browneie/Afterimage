use std::collections::BTreeMap;
use windows::{
    Win32::{
        Foundation::{CloseHandle, FILETIME, HANDLE},
        System::{Diagnostics::ToolHelp::*, Performance::*, ProcessStatus::*, Threading::*},
    },
    core::HSTRING,
};

fn each_process(mut f: impl FnMut(&PROCESSENTRY32W)) {
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return };
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut e).is_ok();
        while more {
            f(&e);
            more = Process32NextW(list, &mut e).is_ok();
        }
        let _ = CloseHandle(list);
    }
}

/// The processes with this program name.
pub fn find(exe: &str) -> Vec<u32> {
    let mut found = Vec::new();
    each_process(|e| {
        let name = String::from_utf16_lossy(&e.szExeFile);
        if name.split('\0').next().unwrap_or_default().eq_ignore_ascii_case(exe) {
            found.push(e.th32ProcessID);
        }
    });
    found
}

fn threads(pid: u32) -> u32 {
    let mut count = 0;
    each_process(|e| {
        if e.th32ProcessID == pid {
            count = e.cntThreads;
        }
    });
    count
}

/// Measures one process, the same way for this program and for the shipping app.
pub struct Meter {
    pid: u32,
    process: HANDLE,
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
    cpu: f64,
    started: std::time::Instant,
    samples: u32,
    used: BTreeMap<String, f64>,
    gpu_memory: f64,
    peak: usize,
}

#[derive(Default, Clone)]
pub struct Usage {
    pub private_mb: f64,
    pub peak_mb: f64,
    pub working_mb: f64,
    pub cpu_percent: f64,
    pub gpu: BTreeMap<String, f64>,
    pub gpu_memory_mb: f64,
}

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "RAM {:.0} MB (peak {:.0}, in use {:.0}), processor {:.1}% of one core, ",
            self.private_mb, self.peak_mb, self.working_mb, self.cpu_percent
        )?;
        let gpu: Vec<_> = self.gpu.iter().filter(|g| *g.1 >= 0.05).map(|(n, v)| format!("{n} {v:.1}%")).collect();
        write!(f, "GPU {}, graphics memory {:.0} MB", if gpu.is_empty() { "under 0.1%".into() } else { gpu.join(" + ") }, self.gpu_memory_mb)
    }
}

const MB: f64 = 1e6;

fn memory(process: HANDLE) -> PROCESS_MEMORY_COUNTERS_EX {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    unsafe {
        let _ = GetProcessMemoryInfo(process, &raw mut m as *mut _, size_of_val(&m) as u32);
    }
    m
}

fn cpu_seconds(process: HANDLE) -> f64 {
    let (mut kernel, mut user, mut unused) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
    let exit = &raw mut unused;
    unsafe {
        let _ = GetProcessTimes(process, exit, exit, &mut kernel, &mut user);
    }
    let seconds = |t: FILETIME| ((t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64) as f64 / 1e7;
    seconds(kernel) + seconds(user)
}

impl Meter {
    pub fn new(pid: u32) -> windows::core::Result<Self> {
        unsafe {
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?;
            let (mut query, mut engines, mut memory) = Default::default();
            // Without these counters the GPU numbers stay at 0; the rest still works.
            PdhOpenQueryW(None, 0, &mut query);
            PdhAddEnglishCounterW(query, &HSTRING::from(format!(r"\GPU Engine(pid_{pid}_*)\Utilization Percentage")), 0, &mut engines);
            PdhAddEnglishCounterW(query, &HSTRING::from(format!(r"\GPU Process Memory(pid_{pid}_*)\Dedicated Usage")), 0, &mut memory);
            PdhCollectQueryData(query);
            Ok(Self {
                pid,
                process,
                query,
                engines,
                memory,
                cpu: cpu_seconds(process),
                started: std::time::Instant::now(),
                samples: 0,
                used: BTreeMap::new(),
                gpu_memory: 0.0,
                peak: 0,
            })
        }
    }

    /// Call about once a second.
    pub fn sample(&mut self) {
        self.peak = self.peak.max(memory(self.process).PrivateUsage);
        self.samples += 1;
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return;
        }
        for (name, value) in read(self.engines) {
            let kind = name.rsplit_once("engtype_").map_or("other", |n| n.1);
            *self.used.entry(kind.into()).or_default() += value;
        }
        self.gpu_memory += read(self.memory).iter().map(|v| v.1).sum::<f64>();
    }

    pub fn graphics_mb(&self) -> f64 {
        unsafe { PdhCollectQueryData(self.query) };
        read(self.memory).iter().map(|v| v.1).sum::<f64>() / MB
    }

    pub fn private_mb(&self) -> f64 {
        memory(self.process).PrivateUsage as f64 / MB
    }

    /// Threads and handles.
    pub fn counts(&self) -> (u32, u32) {
        let mut handles = 0;
        let _ = unsafe { GetProcessHandleCount(self.process, &mut handles) };
        (threads(self.pid), handles)
    }

    pub fn usage(&self) -> Usage {
        let m = memory(self.process);
        let n = self.samples.max(1) as f64;
        Usage {
            private_mb: m.PrivateUsage as f64 / MB,
            peak_mb: self.peak.max(m.PrivateUsage) as f64 / MB,
            working_mb: m.WorkingSetSize as f64 / MB,
            cpu_percent: (cpu_seconds(self.process) - self.cpu) / self.started.elapsed().as_secs_f64().max(0.001) * 100.0,
            gpu: self.used.iter().map(|(k, v)| (k.clone(), v / n)).collect(),
            gpu_memory_mb: self.gpu_memory / n / MB,
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
            let _ = CloseHandle(self.process);
        }
    }
}

fn read(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
    unsafe {
        let (mut size, mut count) = (0, 0);
        PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
        if size == 0 {
            return Vec::new();
        }
        // The names go after the items, in the same buffer.
        let mut buffer = vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); size as usize / size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>() + 1];
        if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(buffer.as_mut_ptr())) != 0 {
            return Vec::new();
        }
        let items = &buffer[..count as usize];
        items.iter().map(|i| (i.szName.to_string().unwrap_or_default(), i.FmtValue.Anonymous.doubleValue)).collect()
    }
}
