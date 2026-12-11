/// Windows WeChat 进程内存密钥扫描器
///
/// 使用 Windows API：
/// - CreateToolhelp32Snapshot + Process32Next: 枚举进程找 Weixin.exe
/// - OpenProcess: 获取进程句柄（需要 PROCESS_VM_READ | PROCESS_QUERY_INFORMATION）
/// - VirtualQueryEx: 枚举内存区域
/// - ReadProcessMemory: 读取内存内容
use anyhow::{bail, Result};
use std::path::Path;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32First, Process32Next, PROCESSENTRY32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT,
};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ};

use super::{
    collect_db_salts, is_writable_readable_page, match_raw_keys, scan_key_patterns, KeyEntry,
    MAX_PATTERN_BYTES,
};

const CHUNK_SIZE: usize = 2 * 1024 * 1024;

/// 所有 Weixin.exe 进程的 PID（主进程、子进程、多开的账号都叫这个名字）
pub(crate) fn find_wechat_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    // SAFETY: 标准的进程快照遍历
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return pids;
        };
        let mut entry = PROCESSENTRY32 {
            dwSize: std::mem::size_of::<PROCESSENTRY32>() as u32,
            ..Default::default()
        };
        let mut next = Process32First(snap, &mut entry);
        while next.is_ok() {
            let name =
                std::ffi::CStr::from_ptr(entry.szExeFile.as_ptr() as *const i8).to_string_lossy();
            if name.eq_ignore_ascii_case("Weixin.exe") {
                pids.push(entry.th32ProcessID);
            }
            next = Process32Next(snap, &mut entry);
        }
        let _ = CloseHandle(snap);
    }
    pids
}

/// 依次打开每个微信进程交给 `scan`，直到它返回 Some；一个都打不开时报错。
pub(crate) fn scan_wechat_processes<T>(
    mut scan: impl FnMut(HANDLE) -> Option<T>,
) -> Result<Option<T>> {
    let pids = find_wechat_pids();
    if pids.is_empty() {
        bail!("当前环境未检测到微信进程（Weixin.exe）。如果微信已经打开，说明当前环境（如沙箱）看不到它，请在普通终端里运行");
    }
    let mut opened = false;
    for pid in pids {
        // SAFETY: 只请求读取权限，用完即关闭
        let process =
            unsafe { OpenProcess(PROCESS_VM_READ | PROCESS_QUERY_INFORMATION, false, pid) };
        let Ok(process) = process else {
            continue;
        };
        opened = true;
        let found = scan(process);
        unsafe {
            let _ = CloseHandle(process);
        }
        if found.is_some() {
            return Ok(found);
        }
    }
    if !opened {
        bail!("OpenProcess 失败，请以管理员权限运行");
    }
    Ok(None)
}

pub fn scan_keys(db_dir: &Path) -> Result<Vec<KeyEntry>> {
    let db_salts = collect_db_salts(db_dir);
    eprintln!("找到 {} 个加密数据库", db_salts.len());

    eprintln!("扫描进程内存...");
    let mut raw_keys = Vec::new();
    let mut processes = 0;
    scan_wechat_processes(|process| {
        processes += 1;
        scan_memory(process, &mut raw_keys);
        None::<()>
    })?;
    eprintln!("扫描了 {} 个微信进程，找到 {} 个候选密钥", processes, raw_keys.len());

    let entries = match_raw_keys(db_dir, &raw_keys, &db_salts);
    eprintln!(
        "匹配到 {}/{} 个数据库密钥（来自 {} 个候选 key）",
        entries.len(),
        db_salts.len(),
        raw_keys.len()
    );
    Ok(entries)
}

fn scan_memory(process: HANDLE, results: &mut Vec<(String, String)>) {
    scan_readable_memory(process, MAX_PATTERN_BYTES, |_, _| true, |buf| {
        scan_key_patterns(buf, results);
        None::<()>
    });
}

/// 逐块读取进程里已提交、可读写的内存交给 `scan`，它返回 Some 就停。
/// 相邻两块重叠 `overlap` 字节，跨块的目标也找得到；`accept(保护属性, 区域大小)` 再筛一遍区域。
pub(crate) fn scan_readable_memory<T>(
    process: HANDLE,
    overlap: usize,
    accept: impl Fn(u32, usize) -> bool,
    mut scan: impl FnMut(&[u8]) -> Option<T>,
) -> Option<T> {
    let mut addr = 0usize;
    loop {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: VirtualQueryEx 枚举进程内存区域
        let ret = unsafe {
            VirtualQueryEx(
                process,
                Some(addr as *const _),
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if ret == 0 {
            return None;
        }
        let (base, size) = (mbi.BaseAddress as usize, mbi.RegionSize);
        let protect = mbi.Protect.0;
        if mbi.State == MEM_COMMIT && is_writable_readable_page(protect) && accept(protect, size) {
            let mut offset = 0usize;
            while offset < size {
                let chunk_size = std::cmp::min(CHUNK_SIZE, size - offset);
                let mut buf = vec![0u8; chunk_size];
                let mut bytes_read = 0usize;
                // SAFETY: ReadProcessMemory 读取目标进程内存，写进自己的缓冲区
                let ok = unsafe {
                    ReadProcessMemory(
                        process,
                        (base + offset) as *const _,
                        buf.as_mut_ptr() as *mut _,
                        chunk_size,
                        Some(&mut bytes_read),
                    )
                    .is_ok()
                };
                if ok && bytes_read > 0 {
                    buf.truncate(bytes_read);
                    if let Some(found) = scan(&buf) {
                        return Some(found);
                    }
                }
                offset += if chunk_size > overlap { chunk_size - overlap } else { chunk_size };
            }
        }
        addr = base.saturating_add(size);
        if addr == 0 {
            return None; // overflow
        }
    }
}
