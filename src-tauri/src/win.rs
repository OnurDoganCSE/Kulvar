//! Small Win32 helpers so we don't shell out to tasklist / taskkill / reg.exe
//! (hidden console tools are a pattern antivirus heuristics dislike).
//! Only Discord processes and our own HKCU Run value are ever touched.

use std::ffi::c_void;

use anyhow::{bail, Result};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
        Threading::{OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE},
    },
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

/// PIDs of all processes whose image name equals `exe` (case-insensitive).
pub fn pids(exe: &str) -> Vec<u32> {
    let mut out = Vec::new();
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return out;
        }
        let _g = Handle(snap);
        let mut e: PROCESSENTRY32W = std::mem::zeroed();
        e.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut ok = Process32FirstW(snap, &mut e) != 0;
        while ok {
            let len = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..len]).eq_ignore_ascii_case(exe) {
                out.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e) != 0;
        }
    }
    out
}

/// Command line of a process owned by the same user (ProcessCommandLineInformation).
pub fn cmdline(pid: u32) -> Option<String> {
    use windows_sys::Wdk::System::Threading::NtQueryInformationProcess;
    const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let _g = Handle(h);
        let mut need = 0u32;
        NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, std::ptr::null_mut(), 0, &mut need);
        if need == 0 || need > 1 << 20 {
            return None;
        }
        // u64 buffer keeps the UNICODE_STRING header pointer-aligned.
        let mut buf = vec![0u64; (need as usize).div_ceil(8)];
        let st = NtQueryInformationProcess(h, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr() as *mut c_void, need, &mut need);
        if st < 0 {
            return None;
        }
        #[repr(C)]
        struct UnicodeString {
            len: u16,
            _max: u16,
            buf: *const u16,
        }
        let us = &*(buf.as_ptr() as *const UnicodeString);
        if us.buf.is_null() {
            return Some(String::new());
        }
        let s = std::slice::from_raw_parts(us.buf, us.len as usize / 2);
        Some(String::from_utf16_lossy(s))
    }
}

pub fn terminate(pid: u32) -> bool {
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return false;
        }
        let _g = Handle(h);
        TerminateProcess(h, 0) != 0
    }
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Sets (or with `None` removes) a per-user autostart value. No admin needed.
pub fn set_run_value(name: &str, command: Option<&str>) -> Result<()> {
    let (key, name) = (wide(RUN_KEY), wide(name));
    unsafe {
        match command {
            Some(cmd) => {
                let data = wide(cmd);
                let rc = RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr() as *const c_void, (data.len() * 2) as u32);
                if rc != 0 {
                    bail!("başlangıç kaydı eklenemedi (hata {rc})");
                }
            }
            None => {
                // ERROR_FILE_NOT_FOUND (2) just means it was never there.
                let rc = RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr());
                if rc != 0 && rc != 2 {
                    bail!("başlangıç kaydı silinemedi (hata {rc})");
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn finds_own_process_and_cmdline() {
        let me = std::process::id();
        let exe = std::env::current_exe().unwrap();
        let name = exe.file_name().unwrap().to_string_lossy().to_string();
        assert!(super::pids(&name).contains(&me));
        let cl = super::cmdline(me).unwrap();
        assert!(cl.to_lowercase().contains(&name.to_lowercase()), "{cl}");
    }
}
