use std::ffi::c_void;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE,
    ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE,
    HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, WaitNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};

const OWNER_ONLY_SDDL: &str = "D:P(A;;GA;;;OW)";

fn wide(value: &str) -> Vec<u16> {
    std::ffi::OsStr::new(value)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn make_security_attributes() -> (SECURITY_ATTRIBUTES, *mut c_void) {
    let sddl = wide(OWNER_ONLY_SDDL);
    let mut descriptor: *mut c_void = ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            ptr::null_mut(),
        )
    };
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    if ok == 0 {
        return (sa, ptr::null_mut());
    }
    (sa, descriptor)
}

pub struct PipeStream {
    handle: HANDLE,
}

unsafe impl Send for PipeStream {}
unsafe impl Sync for PipeStream {}

impl PipeStream {
    pub fn from_handle(handle: HANDLE) -> Self {
        Self { handle }
    }
}

impl Read for PipeStream {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read: u32 = 0;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut read,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code == ERROR_BROKEN_PIPE {
                return Ok(0);
            }
            return Err(io::Error::last_os_error());
        }
        Ok(read as usize)
    }
}

impl Write for PipeStream {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut written: u32 = 0;
        let ok = unsafe {
            WriteFile(
                self.handle,
                buffer.as_ptr(),
                buffer.len() as u32,
                &mut written,
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        if !self.handle.is_null() && self.handle != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

// The first instance handle must be transferred out of the listener when accepted.
// We keep it in an UnsafeCell-like holder so &self accept can take it exactly once.
fn create_pipe_instance(name: &[u16], first: bool) -> Result<HANDLE, u32> {
    let (sa, descriptor) = make_security_attributes();
    let open_mode = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            PIPE_UNLIMITED_INSTANCES,
            65_536,
            65_536,
            0,
            &sa,
        )
    };
    if !descriptor.is_null() {
        unsafe {
            LocalFree(descriptor);
        }
    }
    if handle == INVALID_HANDLE_VALUE {
        return Err(unsafe { GetLastError() });
    }
    Ok(handle)
}

pub struct PipeListener {
    inner: std::sync::Mutex<Option<HANDLE>>,
    name: Vec<u16>,
}

unsafe impl Send for PipeListener {}
unsafe impl Sync for PipeListener {}

impl PipeListener {
    pub fn bind(name: &str) -> Result<Self, u32> {
        let wide_name = wide(name);
        let first = create_pipe_instance(&wide_name, true)?;
        Ok(Self {
            inner: std::sync::Mutex::new(Some(first)),
            name: wide_name,
        })
    }

    pub fn accept(&self) -> io::Result<PipeStream> {
        let handle = {
            let mut guard = self.inner.lock().unwrap();
            match guard.take() {
                Some(first) => first,
                None => create_pipe_instance(&self.name, false).map_err(|code| io::Error::from_raw_os_error(code as i32))?,
            }
        };
        let ok = unsafe { ConnectNamedPipe(handle, ptr::null_mut()) };
        if ok == 0 {
            let code = unsafe { GetLastError() };
            if code != ERROR_PIPE_CONNECTED {
                unsafe {
                    CloseHandle(handle);
                }
                return Err(io::Error::from_raw_os_error(code as i32));
            }
        }
        Ok(PipeStream::from_handle(handle))
    }
}

impl Drop for PipeListener {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.lock() {
            if let Some(handle) = guard.take() {
                if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                    unsafe {
                        CloseHandle(handle);
                    }
                }
            }
        }
    }
}

pub fn connect_pipe(name: &str, timeout_ms: u64) -> io::Result<PipeStream> {
    let wide_name = wide(name);
    let started = Instant::now();
    loop {
        let handle = unsafe {
            CreateFileW(
                wide_name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                ptr::null_mut(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            return Ok(PipeStream::from_handle(handle));
        }
        let code = unsafe { GetLastError() };
        if code == ERROR_PIPE_BUSY {
            let remaining = timeout_ms.saturating_sub(started.elapsed().as_millis() as u64);
            if remaining == 0 {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Named pipe busy"));
            }
            unsafe {
                WaitNamedPipeW(wide_name.as_ptr(), remaining.min(u32::MAX as u64) as u32);
            }
            continue;
        }
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_ACCESS_DENIED {
            if started.elapsed() < Duration::from_millis(timeout_ms) {
                std::thread::sleep(Duration::from_millis(25));
                continue;
            }
        }
        return Err(io::Error::from_raw_os_error(code as i32));
    }
}
