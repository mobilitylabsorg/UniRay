//! Authenticate the live socket peer against the code signature approved at installation.
use std::ffi::c_void;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::ptr::{null, null_mut};

type CfRef = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFDataCreate(allocator: CfRef, bytes: *const u8, length: isize) -> CfRef;
    fn CFStringCreateWithBytes(
        allocator: CfRef,
        bytes: *const u8,
        length: isize,
        encoding: u32,
        external: u8,
    ) -> CfRef;
    fn CFDictionaryCreate(
        allocator: CfRef,
        keys: *const CfRef,
        values: *const CfRef,
        count: isize,
        key_callbacks: CfRef,
        value_callbacks: CfRef,
    ) -> CfRef;
    fn CFRelease(value: CfRef);
}

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecGuestAttributeAudit: CfRef;
    fn SecCodeCopyGuestWithAttributes(
        host: CfRef,
        attributes: CfRef,
        flags: u32,
        output: *mut CfRef,
    ) -> i32;
    fn SecRequirementCreateWithString(text: CfRef, flags: u32, requirement: *mut CfRef) -> i32;
    fn SecCodeCheckValidity(code: CfRef, flags: u32, requirement: CfRef) -> i32;
}

struct Cf(CfRef);

impl Cf {
    fn owned(value: CfRef) -> io::Result<Self> {
        if value.is_null() {
            Err(io::Error::other("cannot allocate code-signing object"))
        } else {
            Ok(Self(value))
        }
    }
}

impl Drop for Cf {
    fn drop(&mut self) {
        // SAFETY: each object is a non-null reference obtained under the Create/Copy rule.
        unsafe { CFRelease(self.0) };
    }
}

fn checked(status: i32) -> io::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("code signature check failed ({status})"),
        ))
    }
}

pub fn peer(stream: &UnixStream) -> io::Result<[u32; 8]> {
    // Darwin's audit_token_t is eight 32-bit words.
    let mut token = [0u32; 8];
    let mut size = size_of_val(&token) as libc::socklen_t;
    // SAFETY: getsockopt receives a live socket and an output buffer of the requested size.
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != size_of_val(&token) {
        return Err(io::Error::other("unexpected audit token size"));
    }
    Ok(token)
}

pub fn verify(token: &[u32; 8], cdhash: &str) -> io::Result<()> {
    if cdhash.len() != 40 || !cdhash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid approved code signature",
        ));
    }
    let requirement = format!("cdhash H\"{cdhash}\"");
    // SAFETY: the CF objects and the pointed-to dictionary entries stay live for each call.
    // The dictionary uses borrowed entries since its callback pointers are null.
    unsafe {
        let data = Cf::owned(CFDataCreate(
            null(),
            token.as_ptr().cast(),
            size_of_val(token) as isize,
        ))?;
        let key = kSecGuestAttributeAudit;
        let attributes = Cf::owned(CFDictionaryCreate(null(), &key, &data.0, 1, null(), null()))?;
        let mut guest = null();
        checked(SecCodeCopyGuestWithAttributes(
            null(),
            attributes.0,
            0,
            &mut guest,
        ))?;
        let guest = Cf::owned(guest)?;
        const UTF8: u32 = 0x0800_0100;
        let text = Cf::owned(CFStringCreateWithBytes(
            null(),
            requirement.as_ptr(),
            requirement.len() as isize,
            UTF8,
            0,
        ))?;
        let mut rule: CfRef = null_mut();
        checked(SecRequirementCreateWithString(text.0, 0, &mut rule))?;
        let rule = Cf::owned(rule)?;
        checked(SecCodeCheckValidity(guest.0, 0, rule.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn kernel_socket_identity_matches_only_the_pinned_signed_process() {
        let (socket, _peer) = UnixStream::pair().unwrap();
        let token = peer(&socket).unwrap();
        let code = Command::new("/usr/bin/codesign")
            .args(["-d", "--verbose=4"])
            .arg(std::env::current_exe().unwrap())
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&code.stderr);
        let hash = output
            .lines()
            .find_map(|line| line.strip_prefix("CDHash="))
            .unwrap();
        verify(&token, hash).unwrap();
        assert!(verify(&token, "0000000000000000000000000000000000000000").is_err());
        assert!(verify(&token, "invalid").is_err());
    }
}
