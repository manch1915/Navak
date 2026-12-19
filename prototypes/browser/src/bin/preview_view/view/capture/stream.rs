//! The encoder receives an owned, seekable COM stream. It cannot grow the
//! buffer past the frame limit or keep its bytes alive after a cancelled call.
use super::MAX_BYTES;
use std::ffi::c_void;
use std::sync::{Arc, Mutex, PoisonError};
use windows::Win32::Foundation::{
    E_NOTIMPL, E_POINTER, S_FALSE, S_OK, STG_E_INVALIDFUNCTION, STG_E_MEDIUMFULL, STG_E_REVERTED,
};
use windows::Win32::System::Com::*;
use windows::core::{HRESULT, Ref, Result, implement};

struct Buffer {
    bytes: Option<Vec<u8>>,
    position: usize,
}

pub(super) struct Sink(Arc<Mutex<Buffer>>);

impl Sink {
    pub(super) fn new() -> (Self, IStream) {
        let buffer = Arc::new(Mutex::new(Buffer {
            bytes: Some(Vec::with_capacity(MAX_BYTES)),
            position: 0,
        }));
        let stream = Output(buffer.clone()).into();
        (Self(buffer), stream)
    }

    pub(super) fn take(&self) -> Option<Vec<u8>> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .bytes
            .take()
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        drop(self.take());
    }
}

#[implement(IStream)]
struct Output(Arc<Mutex<Buffer>>);

impl ISequentialStream_Impl for Output_Impl {
    fn Write(&self, src: *const c_void, count: u32, written: *mut u32) -> HRESULT {
        // COM supplies a readable source and an optional writable count.
        unsafe {
            if !written.is_null() {
                *written = 0;
            }
        }
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let start = buffer.position;
        let Some(end) = start
            .checked_add(count as usize)
            .filter(|n| *n <= MAX_BYTES)
        else {
            buffer.bytes = None;
            return STG_E_MEDIUMFULL;
        };
        let Some(bytes) = &mut buffer.bytes else {
            return STG_E_REVERTED;
        };
        if count != 0 {
            if src.is_null() {
                return E_POINTER;
            }
            if end > bytes.len() {
                bytes.resize(end, 0);
            }
            // SAFETY: bounds were checked before touching the encoder's input.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    src.cast::<u8>(),
                    bytes.as_mut_ptr().add(start),
                    count as usize,
                );
            }
        }
        buffer.position = end;
        unsafe {
            if !written.is_null() {
                *written = count;
            }
        }
        S_OK
    }

    fn Read(&self, dst: *mut c_void, count: u32, read: *mut u32) -> HRESULT {
        unsafe {
            if !read.is_null() {
                *read = 0;
            }
        }
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(bytes) = &buffer.bytes else {
            return STG_E_REVERTED;
        };
        let len = bytes
            .len()
            .saturating_sub(buffer.position)
            .min(count as usize);
        if len != 0 {
            if dst.is_null() {
                return E_POINTER;
            }
            // SAFETY: COM supplies count writable bytes and the source lies inside our buffer.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(buffer.position),
                    dst.cast::<u8>(),
                    len,
                );
            }
        }
        buffer.position += len;
        unsafe {
            if !read.is_null() {
                *read = len as u32;
            }
        }
        if len == count as usize { S_OK } else { S_FALSE }
    }
}

impl IStream_Impl for Output_Impl {
    fn Seek(&self, offset: i64, origin: STREAM_SEEK, result: *mut u64) -> Result<()> {
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(bytes) = &buffer.bytes else {
            return Err(STG_E_REVERTED.into());
        };
        let start = match origin {
            STREAM_SEEK_SET => 0,
            STREAM_SEEK_CUR => buffer.position,
            STREAM_SEEK_END => bytes.len(),
            _ => return Err(STG_E_INVALIDFUNCTION.into()),
        };
        let Some(pos) = (start as i64)
            .checked_add(offset)
            .filter(|n| (0..=MAX_BYTES as i64).contains(n))
        else {
            buffer.bytes = None;
            return Err(STG_E_MEDIUMFULL.into());
        };
        buffer.position = pos as usize;
        unsafe {
            if !result.is_null() {
                *result = pos as u64;
            }
        }
        Ok(())
    }

    fn SetSize(&self, size: u64) -> Result<()> {
        let mut buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if size > MAX_BYTES as u64 {
            buffer.bytes = None;
            return Err(STG_E_MEDIUMFULL.into());
        }
        buffer
            .bytes
            .as_mut()
            .ok_or_else(|| windows::core::Error::from_hresult(STG_E_REVERTED))?
            .resize(size as usize, 0);
        Ok(())
    }

    fn Stat(&self, out: *mut STATSTG, _: &STATFLAG) -> Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        let buffer = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(bytes) = &buffer.bytes else {
            return Err(STG_E_REVERTED.into());
        };
        unsafe {
            out.write(STATSTG {
                r#type: STGTY_STREAM.0 as u32,
                cbSize: bytes.len() as u64,
                grfMode: STGM_READWRITE,
                ..Default::default()
            });
        }
        Ok(())
    }
    fn Commit(&self, _: &STGC) -> Result<()> {
        Ok(())
    }
    fn Revert(&self) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn CopyTo(&self, _: Ref<IStream>, _: u64, _: *mut u64, _: *mut u64) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn LockRegion(&self, _: u64, _: u64, _: &LOCKTYPE) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn UnlockRegion(&self, _: u64, _: u64, _: u32) -> Result<()> {
        Err(E_NOTIMPL.into())
    }
    fn Clone(&self) -> Result<IStream> {
        Err(E_NOTIMPL.into())
    }
}
