//! Create a staging file with the access descriptor of an open file.

use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::MetadataExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::Path;
use std::ptr;

use windows_sys::Win32::Foundation::{
    ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
    GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
    SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    SetKernelObjectSecurity, SetSecurityDescriptorControl, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_STREAM_INFO, FileStreamInfo, GetFileInformationByHandleEx,
    GetVolumeInformationByHandleW, WRITE_DAC,
};

fn check_encryption(attributes: u32) -> io::Result<()> {
    if attributes & FILE_ATTRIBUTE_ENCRYPTED != 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot replace an EFS-encrypted signature",
        ));
    }
    Ok(())
}

fn check_streams(file: &File) -> io::Result<()> {
    // winnt.h FILE_NAMED_STREAMS: filesystems without streams need no enumeration.
    const NAMED_STREAMS: u32 = 0x0004_0000;
    let mut flags = 0;
    // SAFETY: the file is open, flags is writable, all other optional outputs are omitted.
    if unsafe {
        GetVolumeInformationByHandleW(
            file.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut flags,
            ptr::null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if flags & NAMED_STREAMS == 0 {
        return Ok(());
    }
    let named = || {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "cannot replace a signature with additional data streams",
        )
    };
    let mut buffer = [0u64; 16];
    // SAFETY: the buffer is aligned for FILE_STREAM_INFO and writable for its stated size.
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileStreamInfo,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
        )
    };
    if result == 0 {
        let error = io::Error::last_os_error();
        if matches!(
            error.raw_os_error().map(|v| v as u32),
            Some(ERROR_MORE_DATA | ERROR_INSUFFICIENT_BUFFER)
        ) {
            return Err(named());
        }
        return Err(error);
    }
    // SAFETY: a successful query filled the fixed header within the aligned buffer.
    let first = unsafe { &*buffer.as_ptr().cast::<FILE_STREAM_INFO>() };
    const DEFAULT: &[u8] = b"::$DATA";
    if first.NextEntryOffset != 0 || first.StreamNameLength as usize != DEFAULT.len() * 2 {
        return Err(named());
    }
    let offset = std::mem::offset_of!(FILE_STREAM_INFO, StreamName);
    // SAFETY: the verified name lies inside buffer after the fixed header and is UTF-16 aligned.
    let name = unsafe {
        std::slice::from_raw_parts(
            buffer.as_ptr().cast::<u8>().add(offset).cast::<u16>(),
            DEFAULT.len(),
        )
    };
    if !name
        .iter()
        .copied()
        .eq(DEFAULT.iter().copied().map(u16::from))
    {
        return Err(named());
    }
    Ok(())
}

/// Owner, group and discretionary access list captured from one open file.
pub struct FileAccess {
    descriptor: Vec<u64>,
    protection: u32,
}

impl FileAccess {
    /// Read the access descriptor from an open file with READ_CONTROL access.
    pub fn read(template: &File) -> io::Result<Self> {
        check_encryption(template.metadata()?.file_attributes())?;
        check_streams(template)?;
        let fields =
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let mut length = 0;
        // SAFETY: a size query on the live borrowed handle writes only the requested length.
        unsafe {
            GetKernelObjectSecurity(
                template.as_raw_handle(),
                fields,
                ptr::null_mut(),
                0,
                &mut length,
            );
        }
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut descriptor = vec![0u64; (length as usize).div_ceil(size_of::<u64>())];
        let security = descriptor.as_mut_ptr().cast();
        // SAFETY: the aligned buffer has room for at least length bytes and the handle remains valid.
        let read = unsafe {
            GetKernelObjectSecurity(
                template.as_raw_handle(),
                fields,
                security,
                length,
                &mut length,
            )
        };
        if read == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut control = 0;
        let mut revision = 0;
        // SAFETY: security points to the descriptor just filled and both outputs are valid.
        if unsafe { GetSecurityDescriptorControl(security, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if control & SE_DACL_AUTO_INHERITED != 0 {
            // SAFETY: the self-relative descriptor is writable for the duration of this call.
            if unsafe {
                SetSecurityDescriptorControl(
                    security,
                    SE_DACL_AUTO_INHERIT_REQ,
                    SE_DACL_AUTO_INHERIT_REQ,
                )
            } == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        let protection = if control & SE_DACL_PROTECTED != 0 {
            PROTECTED_DACL_SECURITY_INFORMATION
        } else {
            UNPROTECTED_DACL_SECURITY_INFORMATION
        };
        Ok(Self {
            descriptor,
            protection,
        })
    }

    /// Create a new writable file with this descriptor from its first moment.
    pub fn create(&self, path: &Path) -> io::Result<File> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let path = parent
            .canonicalize()?
            .join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
        let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
        if name.contains(&0) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        name.push(0);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.descriptor.as_ptr().cast_mut().cast(),
            bInheritHandle: 0,
        };
        // SAFETY: the descriptor and NUL-terminated filename stay alive through this call.
        // CREATE_NEW fails without opening the existing file if the proposed name is occupied.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_WRITE | WRITE_DAC,
                FILE_SHARE_READ | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: we own the fresh handle returned by CreateFileW.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    /// Apply the original inheritance controls before the new file is published.
    pub fn apply_inheritance(&self, file: &File) -> io::Result<()> {
        // SAFETY: the borrowed handle and the self-relative descriptor remain valid for this call.
        if unsafe {
            SetKernelObjectSecurity(
                file.as_raw_handle(),
                DACL_SECURITY_INFORMATION | self.protection,
                self.descriptor.as_ptr().cast_mut().cast(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn encrypted_signatures_are_rejected_before_staging() {
        assert!(super::check_encryption(super::FILE_ATTRIBUTE_NORMAL).is_ok());
        let error = super::check_encryption(super::FILE_ATTRIBUTE_ENCRYPTED).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        assert!(error.to_string().contains("EFS"));
    }
}
