//! Minimal `std::sys` shim so `sys/pal/rkos/fs` can be compiled and tested on
//! the host. It only contains what the fs PAL uses; the real build-std tree
//! provides the full modules at the same paths.

pub mod fd;
pub mod helpers;
pub mod pal;
pub mod time;

pub trait AsInner<T> {
    fn as_inner(&self) -> &T;
}
pub trait AsInnerMut<T> {
    fn as_inner_mut(&mut self) -> &mut T;
}
pub trait FromInner<T> {
    fn from_inner(inner: T) -> Self;
}
pub trait IntoInner<T> {
    fn into_inner(self) -> T;
}
