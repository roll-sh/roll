//! The memory of the size models' pages: from the C library's allocator, not the process's own (`mimalloc`). A table's models are laid
//! out and written to by whatever sessions use it, and packed by another thread (`exec::sizing::packed`). mimalloc gives a page back
//! only once the thread that took it allocates again or ends: forty tables used by four sessions that then sat idle held 2.3 GB with
//! 0.5 GB of models left. The C library's memory is anybody's to free, and `give_back` returns every free page of it to the system.

use allocator_api2::alloc::{AllocError, Allocator, Global, GlobalAlloc, Layout, System};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

#[derive(Clone, Copy, Debug, Default)]
pub struct ModelMem;

fn block(p: *mut u8, len: usize) -> Result<NonNull<[u8]>, AllocError> {
    NonNull::new(p).map(|p| NonNull::slice_from_raw_parts(p, len)).ok_or(AllocError)
}

// SAFETY: `System` is the C library's allocator, whichever thread or copy of `ModelMem` asks; an empty layout never reaches it
// (`Global` gives a dangling pointer for one, and takes nothing to free it).
unsafe impl Allocator for ModelMem {
    fn allocate(&self, l: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if l.size() == 0 {
            return Global.allocate(l);
        }
        // SAFETY: not empty.
        block(unsafe { System.alloc(l) }, l.size())
    }

    fn allocate_zeroed(&self, l: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if l.size() == 0 {
            return Global.allocate(l);
        }
        // SAFETY: not empty.
        block(unsafe { System.alloc_zeroed(l) }, l.size())
    }

    unsafe fn deallocate(&self, p: NonNull<u8>, l: Layout) {
        if l.size() != 0 {
            // SAFETY: the caller's: `p` came from here with layout `l`.
            unsafe { System.dealloc(p.as_ptr(), l) };
        }
    }

    unsafe fn grow(&self, p: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if old.size() == 0 || old.align() != new.align() {
            let to = self.allocate(new)?;
            // SAFETY: the caller's: `p` holds `old.size()` bytes, no more than the new block.
            unsafe {
                std::ptr::copy_nonoverlapping(p.as_ptr(), to.cast::<u8>().as_ptr(), old.size());
                self.deallocate(p, old);
            }
            return Ok(to);
        }
        // SAFETY: the caller's; neither is empty, and the alignment is the same.
        block(unsafe { System.realloc(p.as_ptr(), old, new.size()) }, new.size())
    }

    unsafe fn shrink(&self, p: NonNull<u8>, old: Layout, new: Layout) -> Result<NonNull<[u8]>, AllocError> {
        if new.size() == 0 || old.align() != new.align() {
            let to = self.allocate(new)?;
            // SAFETY: the caller's: `p` holds at least `new.size()` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(p.as_ptr(), to.cast::<u8>().as_ptr(), new.size());
                self.deallocate(p, old);
            }
            return Ok(to);
        }
        // SAFETY: the caller's; neither is empty, and the alignment is the same.
        block(unsafe { System.realloc(p.as_ptr(), old, new.size()) }, new.size())
    }
}

/// Models were let go: their memory goes back to the system.
pub fn give_back() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: only returns free pages of the C library's allocator.
    unsafe {
        libc::malloc_trim(0);
    }
}

type Inner<T> = allocator_api2::vec::Vec<T, ModelMem>;

/// A `Vec` in the models' memory.
#[derive(Clone)]
pub struct MVec<T>(Inner<T>);

impl<T> MVec<T> {
    pub const fn new() -> MVec<T> {
        MVec(Inner::new_in(ModelMem))
    }

    pub fn with_capacity(n: usize) -> MVec<T> {
        MVec(Inner::with_capacity_in(n, ModelMem))
    }

    /// `v`'s values after its own.
    pub fn append_vec(&mut self, mut v: Vec<T>) {
        self.0.reserve(v.len());
        // SAFETY: there is room for them, and `v` no longer has them.
        unsafe {
            std::ptr::copy_nonoverlapping(v.as_ptr(), self.0.as_mut_ptr().add(self.0.len()), v.len());
            self.0.set_len(self.0.len() + v.len());
            v.set_len(0);
        }
    }
}

impl<T: Copy> MVec<T> {
    /// (The crate's own goes value by value.)
    #[inline]
    pub fn extend_from_slice(&mut self, b: &[T]) {
        self.0.reserve(b.len());
        // SAFETY: there is room for them; `b` is borrowed, so it isn't this vector's.
        unsafe {
            std::ptr::copy_nonoverlapping(b.as_ptr(), self.0.as_mut_ptr().add(self.0.len()), b.len());
            self.0.set_len(self.0.len() + b.len());
        }
    }
}

impl<T> Default for MVec<T> {
    fn default() -> MVec<T> {
        MVec::new()
    }
}

impl<T> Deref for MVec<T> {
    type Target = Inner<T>;
    fn deref(&self) -> &Inner<T> {
        &self.0
    }
}

impl<T> DerefMut for MVec<T> {
    fn deref_mut(&mut self) -> &mut Inner<T> {
        &mut self.0
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for MVec<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.iter()).finish()
    }
}

impl<T> FromIterator<T> for MVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(all: I) -> MVec<T> {
        let all = all.into_iter();
        let mut v = MVec::with_capacity(all.size_hint().0);
        v.extend(all);
        v
    }
}

impl<T: Copy> From<&[T]> for MVec<T> {
    fn from(b: &[T]) -> MVec<T> {
        let mut v = MVec::with_capacity(b.len());
        v.extend_from_slice(b);
        v
    }
}

impl<'a, T> IntoIterator for &'a MVec<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> std::slice::Iter<'a, T> {
        self.0.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut MVec<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> std::slice::IterMut<'a, T> {
        self.0.iter_mut()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_shrinks_and_clones() {
        let mut v: MVec<u64> = MVec::new();
        assert_eq!((v.len(), v.capacity()), (0, 0));
        v.extend(0..10_000u64);
        v.reserve_exact(5_000);
        let w = v.clone();
        v.truncate(3);
        v.shrink_to_fit();
        assert_eq!((&v[..], v.capacity()), (&[0, 1, 2][..], 3));
        v.clear();
        v.shrink_to_fit();
        assert_eq!(v.capacity(), 0);
        v.push(7);
        assert_eq!((v[0], w.len(), w[9_999]), (7, 10_000, 9_999));
        let mut x = MVec::from(&w[5..8]);
        x.extend_from_slice(&w[..2]);
        x.append_vec(vec![40, 2]);
        assert_eq!(&x[..], &[5, 6, 7, 0, 1, 40, 2]);
    }
}
