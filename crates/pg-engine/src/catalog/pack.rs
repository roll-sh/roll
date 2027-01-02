//! The size models (`heapsim`, `btsim`) as bytes and back, nothing left out: a table nobody has used for a while keeps its model this
//! way (`exec::sizing::packed`). Only ever read by the process that wrote it: no version, and no stored format.

use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::io::{Read, Write};

/// Bytes gathered before they go through the compressor.
const GATHERED: usize = 256 << 10;

pub(crate) struct Out {
    buf: Vec<u8>,
    to: zstd::stream::write::Encoder<'static, Vec<u8>>,
    /// Bytes before compression.
    pub raw: usize,
}

impl Out {
    pub fn new() -> std::io::Result<Out> {
        Ok(Out { buf: Vec::with_capacity(GATHERED + 4096), to: zstd::stream::write::Encoder::new(Vec::new(), 1)?, raw: 0 })
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.raw += b.len();
        self.buf.extend_from_slice(b);
        if self.buf.len() >= GATHERED {
            // (Into a Vec: it can't fail.)
            let _ = self.to.write_all(&self.buf);
            self.buf.clear();
        }
    }

    pub fn finish(mut self) -> std::io::Result<Vec<u8>> {
        self.to.write_all(&self.buf)?;
        let mut v = self.to.finish()?;
        v.shrink_to_fit();
        Ok(v)
    }
}

pub(crate) struct In<'a>(std::io::BufReader<zstd::stream::read::Decoder<'a, std::io::BufReader<&'a [u8]>>>);

impl<'a> In<'a> {
    pub fn new(b: &'a [u8]) -> std::io::Result<In<'a>> {
        Ok(In(std::io::BufReader::with_capacity(GATHERED, zstd::stream::read::Decoder::new(b)?)))
    }

    pub fn array<const N: usize>(&mut self) -> std::io::Result<[u8; N]> {
        let mut b = [0; N];
        self.0.read_exact(&mut b)?;
        Ok(b)
    }
}

pub(crate) trait Pack: Sized {
    fn pack(&self, w: &mut Out);
    fn unpack(r: &mut In) -> std::io::Result<Self>;

    fn pack_all(all: &[Self], w: &mut Out) {
        all.iter().for_each(|x| x.pack(w));
    }

    fn unpack_all(n: usize, r: &mut In) -> std::io::Result<Vec<Self>> {
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(Self::unpack(r)?);
        }
        Ok(v)
    }
}

/// `Pack` of a struct, by all its fields. (The pattern names every one: a field added to the struct doesn't compile until it is here.)
macro_rules! pack_struct {
    ($t:ty { $($f:ident),* $(,)? }) => {
        impl crate::catalog::pack::Pack for $t {
            fn pack(&self, w: &mut crate::catalog::pack::Out) {
                let Self { $($f),* } = self;
                $(crate::catalog::pack::Pack::pack($f, w);)*
            }
            fn unpack(r: &mut crate::catalog::pack::In) -> std::io::Result<Self> {
                $(let $f = crate::catalog::pack::Pack::unpack(r)?;)*
                Ok(Self { $($f),* })
            }
        }
    };
}
pub(crate) use pack_struct;

macro_rules! numbers {
    ($($t:ty),*) => {$(
        impl Pack for $t {
            fn pack(&self, w: &mut Out) {
                w.bytes(&self.to_le_bytes());
            }
            fn unpack(r: &mut In) -> std::io::Result<$t> {
                Ok(<$t>::from_le_bytes(r.array()?))
            }
        }
    )*};
}
numbers!(u16, u32, u64, usize);

impl Pack for u8 {
    fn pack(&self, w: &mut Out) {
        w.bytes(&[*self]);
    }
    fn unpack(r: &mut In) -> std::io::Result<u8> {
        Ok(r.array::<1>()?[0])
    }
    fn pack_all(all: &[u8], w: &mut Out) {
        w.bytes(all);
    }
    fn unpack_all(n: usize, r: &mut In) -> std::io::Result<Vec<u8>> {
        let mut v = vec![0; n];
        r.0.read_exact(&mut v)?;
        Ok(v)
    }
}

impl Pack for bool {
    fn pack(&self, w: &mut Out) {
        w.bytes(&[*self as u8]);
    }
    fn unpack(r: &mut In) -> std::io::Result<bool> {
        Ok(u8::unpack(r)? != 0)
    }
}

impl<T: Pack, const N: usize> Pack for [T; N] {
    fn pack(&self, w: &mut Out) {
        T::pack_all(self, w);
    }
    fn unpack(r: &mut In) -> std::io::Result<[T; N]> {
        T::unpack_all(N, r)?.try_into().map_err(|_| std::io::ErrorKind::InvalidData.into())
    }
}

impl<T: Pack> Pack for Vec<T> {
    fn pack(&self, w: &mut Out) {
        self.len().pack(w);
        T::pack_all(self, w);
    }
    fn unpack(r: &mut In) -> std::io::Result<Vec<T>> {
        let n = usize::unpack(r)?;
        T::unpack_all(n, r)
    }
}

impl<T: Pack> Pack for super::modelmem::MVec<T> {
    fn pack(&self, w: &mut Out) {
        self.len().pack(w);
        T::pack_all(self, w);
    }
    fn unpack(r: &mut In) -> std::io::Result<super::modelmem::MVec<T>> {
        let n = usize::unpack(r)?;
        let mut v = super::modelmem::MVec::with_capacity(n);
        while v.len() < n {
            v.append_vec(T::unpack_all((n - v.len()).min(4096), r)?);
        }
        Ok(v)
    }
}

impl<T: Pack> Pack for Box<[T]> {
    fn pack(&self, w: &mut Out) {
        self.len().pack(w);
        T::pack_all(self, w);
    }
    fn unpack(r: &mut In) -> std::io::Result<Box<[T]>> {
        Ok(Vec::unpack(r)?.into())
    }
}

impl<T: Pack> Pack for Box<T> {
    fn pack(&self, w: &mut Out) {
        (**self).pack(w);
    }
    fn unpack(r: &mut In) -> std::io::Result<Box<T>> {
        Ok(Box::new(T::unpack(r)?))
    }
}

impl<T: Pack> Pack for VecDeque<T> {
    fn pack(&self, w: &mut Out) {
        self.len().pack(w);
        self.iter().for_each(|x| x.pack(w));
    }
    fn unpack(r: &mut In) -> std::io::Result<VecDeque<T>> {
        Ok(Vec::unpack(r)?.into())
    }
}

impl<T: Pack> Pack for Option<T> {
    fn pack(&self, w: &mut Out) {
        self.is_some().pack(w);
        if let Some(x) = self {
            x.pack(w);
        }
    }
    fn unpack(r: &mut In) -> std::io::Result<Option<T>> {
        Ok(if bool::unpack(r)? { Some(T::unpack(r)?) } else { None })
    }
}

impl<A: Pack, B: Pack> Pack for (A, B) {
    fn pack(&self, w: &mut Out) {
        self.0.pack(w);
        self.1.pack(w);
    }
    fn unpack(r: &mut In) -> std::io::Result<(A, B)> {
        Ok((A::unpack(r)?, B::unpack(r)?))
    }
}

impl<A: Pack, B: Pack, C: Pack> Pack for (A, B, C) {
    fn pack(&self, w: &mut Out) {
        self.0.pack(w);
        self.1.pack(w);
        self.2.pack(w);
    }
    fn unpack(r: &mut In) -> std::io::Result<(A, B, C)> {
        Ok((A::unpack(r)?, B::unpack(r)?, C::unpack(r)?))
    }
}

/// (By key: the same map gives the same bytes.)
impl<K: Pack + Ord + Hash + Eq, V: Pack, S: BuildHasher + Default> Pack for HashMap<K, V, S> {
    fn pack(&self, w: &mut Out) {
        let mut all: Vec<(&K, &V)> = self.iter().collect();
        all.sort_unstable_by(|a, b| a.0.cmp(b.0));
        all.len().pack(w);
        for (k, v) in all {
            k.pack(w);
            v.pack(w);
        }
    }
    fn unpack(r: &mut In) -> std::io::Result<HashMap<K, V, S>> {
        let n = usize::unpack(r)?;
        let mut m = HashMap::with_capacity_and_hasher(n, S::default());
        for _ in 0..n {
            let k = K::unpack(r)?;
            m.insert(k, V::unpack(r)?);
        }
        Ok(m)
    }
}
