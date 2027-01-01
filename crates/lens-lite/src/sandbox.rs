use std::process::Child;

#[cfg(unix)]
fn set_limit(resource: i32, value: u64) -> Result<(), String> {
    let limit = libc::rlimit {
        rlim_cur: value as libc::rlim_t,
        rlim_max: value as libc::rlim_t,
    };
    let rc = unsafe { libc::setrlimit(resource as _, &limit) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("setrlimit({resource}) failed: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(target_os = "macos")]
fn apply_sandbox_profile() -> Result<(), String> {
    type SandboxInit = unsafe extern "C" fn(*const std::ffi::c_char, u64, *mut *mut std::ffi::c_char) -> i32;
    type SandboxFree = unsafe extern "C" fn(*mut std::ffi::c_char);
    unsafe extern "C" {
        fn sandbox_init(profile: *const std::ffi::c_char, flags: u64, errorbuf: *mut *mut std::ffi::c_char) -> i32;
        fn sandbox_free_error(errorbuf: *mut std::ffi::c_char);
    }
    let _: SandboxInit = sandbox_init;
    let _: SandboxFree = sandbox_free_error;
    let profile = std::ffi::CString::new(
        "(version 1)(deny default)(allow file-read*)(allow sysctl-read)(allow mach-lookup)(allow network-outbound)(allow signal (target self))",
    )
    .map_err(|_| "sandbox profile contains nul".to_string())?;
    let mut error: *mut std::ffi::c_char = std::ptr::null_mut();
    let rc = unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) };
    if rc == 0 {
        Ok(())
    } else {
        let message = if error.is_null() {
            "sandbox_init failed".to_string()
        } else {
            let text = unsafe { std::ffi::CStr::from_ptr(error) }.to_string_lossy().to_string();
            unsafe { sandbox_free_error(error) };
            format!("sandbox_init failed: {text}")
        };
        Err(message)
    }
}

#[cfg(target_os = "linux")]
fn apply_seccomp_filter() -> Result<(), String> {
    use libc::{BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, SECCOMP_MODE_FILTER, PR_SET_NO_NEW_PRIVS, PR_SET_SECCOMP};

    const BPF_ABS: u32 = libc::BPF_ABS;
    const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
    const SECCOMP_RET_ERRNO: u32 = 0x0005_0000;
    let denied: &[libc::c_long] = &[
        libc::SYS_execve,
        libc::SYS_execveat,
        libc::SYS_fork,
        libc::SYS_vfork,
        libc::SYS_ptrace,
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_chroot,
        libc::SYS_pivot_root,
        libc::SYS_reboot,
        libc::SYS_kexec_load,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_unshare,
        libc::SYS_setns,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_bpf,
        libc::SYS_userfaultfd,
        libc::SYS_perf_event_open,
        libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev,
        libc::SYS_personality,
        libc::SYS_acct,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_settimeofday,
        libc::SYS_clock_settime,
        libc::SYS_adjtimex,
        libc::SYS_open_by_handle_at,
        libc::SYS_name_to_handle_at,
    ];
    let n = denied.len();
    let mut filter: Vec<libc::sock_filter> = Vec::with_capacity(n * 2 + 2);
    for (index, syscall) in denied.iter().enumerate() {
        filter.push(libc::sock_filter {
            code: (BPF_LD | BPF_W | BPF_ABS) as u16,
            jt: 0,
            jf: 0,
            k: 0,
        });
        let jump = (2 * n - 2 * index - 1) as u8;
        filter.push(libc::sock_filter {
            code: (BPF_JMP | BPF_JEQ | BPF_K) as u16,
            jt: jump,
            jf: 0,
            k: *syscall as u32,
        });
    }
    filter.push(libc::sock_filter {
        code: (BPF_RET | BPF_K) as u16,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ALLOW,
    });
    filter.push(libc::sock_filter {
        code: (BPF_RET | BPF_K) as u16,
        jt: 0,
        jf: 0,
        k: SECCOMP_RET_ERRNO | (libc::EACCES as u32 & 0x0000_ffff),
    });
    let program = libc::sock_fprog {
        len: filter.len() as u16,
        filter: filter.as_mut_ptr(),
    };
    let rc = unsafe { libc::prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) };
    if rc != 0 {
        return Err(format!("prctl(PR_SET_NO_NEW_PRIVS) failed: {}", std::io::Error::last_os_error()));
    }
    let rc = unsafe { libc::prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program as *const libc::sock_fprog) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("prctl(PR_SET_SECCOMP) failed: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(unix)]
pub fn apply_worker_sandbox(heap_bytes: u64, time_ms: u64, rss_bytes: u64) -> Result<(), String> {
    let cpu_seconds = ((time_ms + 999) / 1000).max(1) + 1;
    set_limit(libc::RLIMIT_CPU as i32, cpu_seconds)?;
    let _ = set_limit(libc::RLIMIT_CORE as i32, 0);
    #[cfg(target_os = "linux")]
    {
        // V8 reserves a large virtual address range (pointer-compression cage) even
        // when its actual heap is capped; keep a generous virtual ceiling so the
        // isolate can map its cage while heap/RSS caps are enforced separately.
        let address_space = heap_bytes.saturating_add(16 * 1024 * 1024 * 1024);
        set_limit(libc::RLIMIT_AS as i32, address_space)?;
    }
    let _ = (heap_bytes, rss_bytes);
    #[cfg(target_os = "macos")]
    apply_sandbox_profile()?;
    #[cfg(target_os = "linux")]
    apply_seccomp_filter()?;
    Ok(())
}

#[cfg(windows)]
pub fn apply_worker_sandbox(heap_bytes: u64, time_ms: u64, rss_bytes: u64) -> Result<(), String> {
    use windows_sys::Win32::System::SystemServices::PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY;
    use windows_sys::Win32::System::Threading::{ProcessExtensionPointDisablePolicy, SetProcessMitigationPolicy};
    let _ = (heap_bytes, time_ms, rss_bytes);
    // Dynamic-code prohibition would block V8's JIT; disable legacy extension-point
    // injection instead (still a process mitigation policy, compatible with V8).
    let mut policy: PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY = unsafe { std::mem::zeroed() };
    policy.Anonymous.Flags = 1;
    let rc = unsafe {
        SetProcessMitigationPolicy(
            ProcessExtensionPointDisablePolicy,
            &policy as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<PROCESS_MITIGATION_EXTENSION_POINT_DISABLE_POLICY>(),
        )
    };
    if rc == 0 {
        return Err("SetProcessMitigationPolicy(ExtensionPointDisable) failed".to_string());
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
pub fn apply_worker_sandbox(_heap_bytes: u64, _time_ms: u64, _rss_bytes: u64) -> Result<(), String> {
    Err("platform cannot enforce the worker sandbox primitive".to_string())
}

#[cfg(not(windows))]
pub struct WorkerJob;

#[cfg(not(windows))]
impl WorkerJob {
    pub fn attach(_child: &Child, _memory_bytes: u64, _time_ms: u64) -> Result<Self, String> {
        Ok(Self)
    }
}

#[cfg(windows)]
pub struct WorkerJob {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(windows)]
unsafe impl Send for WorkerJob {}

#[cfg(windows)]
impl WorkerJob {
    pub fn attach(child: &Child, memory_bytes: u64, time_ms: u64) -> Result<Self, String> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
            JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_JOB_TIME, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_LIMIT_PROCESS_TIME,
        };
        unsafe {
            let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
            if handle.is_null() {
                return Err("CreateJobObjectW failed".to_string());
            }
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_PROCESS_TIME
                | JOB_OBJECT_LIMIT_JOB_TIME
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS;
            info.BasicLimitInformation.PerProcessUserTimeLimit = time_ms.saturating_mul(10_000) as i64;
            info.BasicLimitInformation.PerJobUserTimeLimit = time_ms.saturating_mul(10_000) as i64;
            info.BasicLimitInformation.ActiveProcessLimit = 1;
            info.ProcessMemoryLimit = memory_bytes as usize;
            info.JobMemoryLimit = memory_bytes as usize;
            let configured = SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if configured == 0 {
                CloseHandle(handle);
                return Err(format!("SetInformationJobObject failed: {}", std::io::Error::last_os_error()));
            }
            let process = child.as_raw_handle() as windows_sys::Win32::Foundation::HANDLE;
            let assigned = AssignProcessToJobObject(handle, process);
            if assigned == 0 {
                CloseHandle(handle);
                return Err(format!("AssignProcessToJobObject failed: {}", std::io::Error::last_os_error()));
            }
            Ok(Self { handle })
        }
    }
}

#[cfg(windows)]
impl Drop for WorkerJob {
    fn drop(&mut self) {
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.handle);
        }
    }
}
