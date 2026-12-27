//! What a helper starts ends with it: a test in the background must not go on beside somebody's game when its job is
//! long closed. Windows keeps the list (a job object), also of programs whose parent is gone by then.

#[cfg(windows)]
pub struct Tied(isize);

#[cfg(windows)]
impl Tied {
    /// This program and all it starts from now on. None: it wasn't possible, then nothing is tied.
    pub fn to(pid: u32) -> Option<Self> {
        use windows_sys::Win32::System::JobObjects::*;
        // SAFETY: plain calls with a value that lives as long as the call; the handle is closed in `drop`.
        let job = unsafe {
            let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if job.is_null() {
                return None;
            }
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let size = size_of_val(&limits) as u32;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size);
            job
        };
        let tied = Self(job as isize);
        let first = tied.take(pid, None);
        // What it had started before we were quick enough. From now on Windows itself adds what is started.
        for (p, begun) in crate::restart::below(pid) {
            tied.take(p, Some(begun));
        }
        first.then_some(tied)
    }

    /// `begun`: only the program that was begun then, and not who has its number by now.
    fn take(&self, pid: u32, begun: Option<u64>) -> bool {
        // This window would end with it.
        if pid == std::process::id() {
            return false;
        }
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::{JobObjects::AssignProcessToJobObject, Threading::*};
        // SAFETY: the handle of the program is closed again here, ours is open.
        unsafe {
            let program = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if program.is_null() {
                return false;
            }
            let same = begun.is_none() || crate::restart::begun_of(program) == begun;
            let ok = same && AssignProcessToJobObject(self.0 as _, program) != 0;
            CloseHandle(program);
            ok
        }
    }

    pub fn end(&self) {
        // SAFETY: the handle is open.
        unsafe { windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0 as _, 1) };
    }
}

#[cfg(windows)]
impl Drop for Tied {
    fn drop(&mut self) {
        // SAFETY: closed once, here. Windows ends what still runs in it.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0 as _) };
    }
}

#[cfg(not(windows))]
pub struct Tied(u32);

#[cfg(not(windows))]
impl Tied {
    pub fn to(pid: u32) -> Option<Self> {
        Some(Self(pid))
    }

    pub fn end(&self) {
        let _ = std::process::Command::new("pkill").args(["-P", &self.0.to_string()]).status();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn alive(pid: u32) -> bool {
        crate::restart::below(std::process::id()).iter().any(|(p, _)| *p == pid) || {
            let out = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
        }
    }

    #[test]
    fn what_was_started_ends_with_it_even_without_its_parent() {
        for close in [false, true] {
            // A shell that starts a program in the background, tells its number, and goes.
            let script = "$p = Start-Process ping -ArgumentList '-n','60','127.0.0.1' -WindowStyle Hidden -PassThru; $p.Id";
            let mut first = Command::new("powershell")
                .args(["-NoProfile", "-Command", &format!("Start-Sleep -Milliseconds 300; {script}")])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let tied = Tied::to(first.id()).expect("tied");
            let mut said = String::new();
            std::io::Read::read_to_string(first.stdout.as_mut().unwrap(), &mut said).unwrap();
            first.wait().unwrap();
            let orphan: u32 = said.trim().parse().unwrap_or_else(|_| panic!("a number, not {said:?}"));
            assert!(alive(orphan), "it goes on without its parent");
            if close { drop(tied) } else { tied.end() }
            let until = Instant::now() + Duration::from_secs(5);
            while alive(orphan) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!alive(orphan), "but not without what it was tied to (closed: {close})");
        }
    }

    /// With numbers Windows really gives out again. It starts hundreds of programs: `cargo test --lib tied -- --ignored`.
    #[test]
    #[ignore = "starts hundreds of programs"]
    fn a_stranger_with_an_old_number_lives_on() {
        // Strangers: each was started by a shell that has gone since, as a game is by its script.
        let mut strangers = std::collections::HashMap::new();
        for _ in 0..20 {
            let mut shell = Command::new("powershell")
                .args(["-NoProfile", "-Command", "(Start-Process ping -ArgumentList '-n','400','127.0.0.1' -WindowStyle Hidden -PassThru).Id"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let gone = shell.id();
            let mut said = String::new();
            std::io::Read::read_to_string(shell.stdout.as_mut().unwrap(), &mut said).unwrap();
            shell.wait().unwrap();
            strangers.insert(gone, said.trim().parse::<u32>().unwrap());
        }
        let everybody = |ids: &std::collections::HashMap<u32, u32>| ids.values().all(|p| alive(*p));
        assert!(everybody(&strangers));
        let mut met = 0;
        let mut starts = 0;
        while met < 3 && starts < 20_000 {
            starts += 1;
            // A shell with a child of its own.
            let mut new = Command::new("cmd").args(["/c", "ping -n 400 127.0.0.1 >nul"]).stdin(Stdio::null()).spawn().unwrap();
            let Some(stranger) = strangers.get(&new.id()) else {
                let tied = Tied::to(new.id());
                drop(tied);
                let _ = new.wait();
                continue;
            };
            met += 1;
            let tied = Tied::to(new.id()).unwrap();
            std::thread::sleep(Duration::from_millis(300));
            let own = crate::restart::below(new.id());
            assert!(!own.is_empty() && own.iter().all(|(p, _)| p != stranger), "its own child, and no stranger");
            if met % 2 == 0 { tied.end() } else { drop(tied) }
            new.wait().unwrap();
            std::thread::sleep(Duration::from_millis(500));
            assert!(own.iter().all(|(p, _)| !alive(*p)), "its own child has ended with it");
            assert!(alive(*stranger), "the stranger lives on");
            println!("after {starts} starts: number {} came back; its old child {stranger} lives on, the new one's {own:?} ended", new.id());
        }
        let all = everybody(&strangers);
        for p in strangers.values() {
            let _ = Command::new("taskkill").args(["/F", "/PID", &p.to_string()]).output();
        }
        assert!(all && met == 3, "{met} numbers came back in {starts} starts");
    }
}
