//! Exact Win32 process memory (`PROCESS_MEMORY_COUNTERS_EX2`), CPU (`GetProcessTimes`),
//! and I/O (`GetProcessIoCounters`) telemetry helpers for Fluent Clipboard benchmarks.

use serde::{Deserialize, Serialize};
use std::mem::size_of;
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

/// Exact layout of Windows SDK `PROCESS_MEMORY_COUNTERS_EX2` (Windows 10 22H2 / Windows 11+).
#[repr(C)]
#[derive(Default, Copy, Clone)]
struct ProcessMemoryCountersEx2 {
    cb: u32,
    page_fault_count: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    quota_peak_paged_pool_usage: usize,
    quota_paged_pool_usage: usize,
    quota_peak_non_paged_pool_usage: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_usage: usize,
    private_working_set_size: usize,
    shared_commit_usage: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessTelemetry {
    pub pid: u32,
    pub private_working_set_bytes: u64,
    pub total_working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub cpu_kernel_100ns: u64,
    pub cpu_user_100ns: u64,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

impl ProcessTelemetry {
    pub fn total_cpu_ms(&self) -> f64 {
        (self.cpu_kernel_100ns + self.cpu_user_100ns) as f64 / 10_000.0
    }

    pub fn private_ws_mib(&self) -> f64 {
        self.private_working_set_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn total_ws_mib(&self) -> f64 {
        self.total_working_set_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn commit_mib(&self) -> f64 {
        self.private_commit_bytes as f64 / (1024.0 * 1024.0)
    }
}

pub fn aggregate_telemetry(items: &[ProcessTelemetry]) -> ProcessTelemetry {
    let mut out = ProcessTelemetry::default();
    for item in items {
        if out.pid == 0 {
            out.pid = item.pid;
        }
        out.private_working_set_bytes += item.private_working_set_bytes;
        out.total_working_set_bytes += item.total_working_set_bytes;
        out.private_commit_bytes += item.private_commit_bytes;
        out.peak_working_set_bytes += item.peak_working_set_bytes;
        out.cpu_kernel_100ns += item.cpu_kernel_100ns;
        out.cpu_user_100ns += item.cpu_user_100ns;
        out.io_read_bytes += item.io_read_bytes;
        out.io_write_bytes += item.io_write_bytes;
    }
    out
}

fn filetime_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Samples exact process memory, CPU ticks, and I/O counters without artificially modifying working sets.
pub fn sample_process_telemetry(pid: u32) -> Result<ProcessTelemetry, String> {
    // SAFETY: OpenProcess returns an owned kernel handle or an error; closed unconditionally via CloseHandle.
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        .map_err(|e| format!("OpenProcess({pid}) failed: {e}"))?;

        let mut counters = ProcessMemoryCountersEx2 {
            cb: size_of::<ProcessMemoryCountersEx2>() as u32,
            ..Default::default()
        };

        let ok = K32GetProcessMemoryInfo(
            handle,
            (&mut counters as *mut ProcessMemoryCountersEx2).cast::<PROCESS_MEMORY_COUNTERS>(),
            counters.cb,
        )
        .as_bool();

        if !ok {
            let _ = CloseHandle(handle);
            return Err(format!("K32GetProcessMemoryInfo({pid}) failed"));
        }

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user).map_err(|e| {
            let _ = CloseHandle(handle);
            format!("GetProcessTimes({pid}) failed: {e}")
        })?;

        let mut io = IO_COUNTERS::default();
        let _ = GetProcessIoCounters(handle, &mut io);

        let _ = CloseHandle(handle);

        Ok(ProcessTelemetry {
            pid,
            private_working_set_bytes: counters.private_working_set_size as u64,
            total_working_set_bytes: counters.working_set_size as u64,
            private_commit_bytes: counters.private_usage as u64,
            peak_working_set_bytes: counters.peak_working_set_size as u64,
            cpu_kernel_100ns: filetime_to_u64(kernel),
            cpu_user_100ns: filetime_to_u64(user),
            io_read_bytes: io.ReadTransferCount,
            io_write_bytes: io.WriteTransferCount,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_real_win32_memory_and_cpu_for_current_process() {
        let snap = sample_process_telemetry(std::process::id()).expect("sample current process");
        assert!(snap.private_working_set_bytes > 100_000);
        assert!(snap.total_working_set_bytes >= snap.private_working_set_bytes);
        assert!(snap.private_commit_bytes > 100_000);
        assert!(snap.peak_working_set_bytes >= snap.total_working_set_bytes);
    }
}
