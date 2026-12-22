//! Sector-aligned staging for direct WAL I/O. Linux forbids concurrent
//! fork with direct I/O from private pages. A shared anonymous mapping
//! also provides the alignment without a custom allocator.

use super::DFile;
use std::cell::RefCell;
use std::io;

struct Buffer(*mut libc::c_void, usize);

impl Buffer {
    fn new(len: usize) -> io::Result<Self> {
        if len > isize::MAX as usize {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        // SAFETY: positive length, no fixed address, no backing descriptor.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        let buffer = Self(ptr, len);
        if ptr.is_null() {
            return Err(io::ErrorKind::OutOfMemory.into());
        }
        Ok(buffer)
    }

    fn bytes(&mut self) -> &mut [u8] {
        // SAFETY: exclusive borrow of our live, zero-initialized mapping.
        unsafe { std::slice::from_raw_parts_mut(self.0.cast(), self.1) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: release exactly the mapping returned by mmap, once.
        unsafe { libc::munmap(self.0, self.1) };
    }
}

pub(super) fn zero(file: &DFile, offset: u64, len: usize) -> io::Result<()> {
    file.write_all_at(Buffer::new(len)?.bytes(), offset)
}

pub(super) fn write(file: &DFile, offset: u64, data: &[u8]) -> io::Result<()> {
    let write = |buf: &mut Buffer| {
        let bytes = &mut buf.bytes()[..data.len()];
        bytes.copy_from_slice(data);
        // A small direct write straddling a 4 KiB block can take far
        // longer than two sector writes. Both pieces precede the same
        // fdatasync. Keep large sequential writes together.
        let first = 4096 - (offset % 4096) as usize;
        if bytes.len() <= 4096 && bytes.len() > first {
            file.write_all_at(&bytes[..first], offset)?;
            file.write_all_at(&bytes[first..], offset + first as u64)
        } else {
            file.write_all_at(bytes, offset)
        }
    };
    if data.len() > 4096 {
        return write(&mut Buffer::new(data.len())?);
    }
    thread_local! {
        static PAGE: RefCell<Option<Buffer>> = const { RefCell::new(None) };
    }
    PAGE.try_with(|page| {
        let mut page = page.borrow_mut();
        if page.is_none() {
            *page = Some(Buffer::new(4096)?);
        }
        write(page.as_mut().unwrap())
    })
    .unwrap_or_else(|_| write(&mut Buffer::new(4096)?))
}
