//! Writing files so that nobody sees half of one: the function lives in `sfx-ipc`, where the
//! install service uses it too.

pub use sfx_ipc::files::write_atomic;
