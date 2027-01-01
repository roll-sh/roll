//! A value the copies of a catalog share until one of them changes it. Each command and each step a
//! transaction takes after others' DDL copies its catalog: a cluster's thousands of roles were copied,
//! and compared, every time.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

#[derive(Debug, Default)]
pub struct OnWrite<T>(Arc<T>);

impl<T> OnWrite<T> {
    /// Whether the two are one value, never changed since they were one.
    pub fn is(&self, o: &Self) -> bool {
        Arc::ptr_eq(&self.0, &o.0)
    }
}

/// Which value an `OnWrite` was, without keeping it. (Its place isn't given to another while this is there.)
#[derive(Debug)]
pub struct Seen<T>(std::sync::Weak<T>);

impl<T> OnWrite<T> {
    pub fn seen(&self) -> Seen<T> {
        Seen(Arc::downgrade(&self.0))
    }

    /// Whether it is still the value seen.
    pub fn is_seen(&self, o: &Seen<T>) -> bool {
        std::ptr::eq(Arc::as_ptr(&self.0), o.0.as_ptr())
    }
}

impl<T> Clone for OnWrite<T> {
    fn clone(&self) -> Self {
        OnWrite(self.0.clone())
    }
}

impl<T> From<T> for OnWrite<T> {
    fn from(v: T) -> Self {
        OnWrite(Arc::new(v))
    }
}

impl<T> Deref for OnWrite<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// (To write: a copy of its own, if another has it too.)
impl<T: Clone> DerefMut for OnWrite<T> {
    fn deref_mut(&mut self) -> &mut T {
        Arc::make_mut(&mut self.0)
    }
}

impl<T: PartialEq> PartialEq for OnWrite<T> {
    fn eq(&self, o: &Self) -> bool {
        self.is(o) || *self.0 == *o.0
    }
}

impl<T: Serialize> Serialize for OnWrite<T> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(s)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for OnWrite<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        T::deserialize(d).map(Self::from)
    }
}
