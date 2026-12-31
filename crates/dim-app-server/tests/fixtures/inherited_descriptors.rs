pub(crate) async fn while_child_inherits_descriptors<T>(operation: impl Future<Output = T>) -> T {
    use std::{
        ffi::c_void,
        io::{Read, Write},
        os::{fd::AsRawFd, unix::net::UnixStream, unix::process::CommandExt},
        time::Duration,
    };
    unsafe extern "C" {
        fn read(fd: i32, buffer: *mut c_void, count: usize) -> isize;
        fn write(fd: i32, buffer: *const c_void, count: usize) -> isize;
    }

    let (mut parent, child) = UnixStream::pair().unwrap();
    parent
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let spawning = std::thread::spawn(move || {
        let fd = child.as_raw_fd();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.arg("--list").stdout(std::process::Stdio::null());
        // SAFETY: the child uses only async-signal-safe read/write before exec;
        // its socket and both one-byte buffers remain live throughout the calls.
        unsafe {
            command.pre_exec(move || {
                let mut byte = 1_u8;
                if write(fd, (&raw const byte).cast(), 1) != 1
                    || read(fd, (&raw mut byte).cast(), 1) != 1
                {
                    return Err(std::io::Error::from_raw_os_error(5));
                }
                Ok(())
            });
        }
        command.spawn().unwrap().wait().unwrap()
    });
    let mut ready = [0];
    parent.read_exact(&mut ready).unwrap();
    assert_eq!(ready, [1]);
    let result = operation.await;
    parent.write_all(&[1]).unwrap();
    assert!(spawning.join().unwrap().success());
    result
}
