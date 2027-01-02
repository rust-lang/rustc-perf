// The resolver walks the chain to determine that `S` is absent from the macro
// namespace. The non-glob and glob scopes used to repeat the same lookup at
// each step, doubling the work for every module added.
// Keep the chain at 24 modules so affected compilers can finish in about a second.
// https://github.com/rust-lang/rust/issues/168191

pub mod m1 {pub struct S;}
pub mod m2 {pub use crate::m1::S;}
pub mod m3 {pub use crate::m2::S;}
pub mod m4 {pub use crate::m3::S;}
pub mod m5 {pub use crate::m4::S;}
pub mod m6 {pub use crate::m5::S;}
pub mod m7 {pub use crate::m6::S;}
pub mod m8 {pub use crate::m7::S;}
pub mod m9 {pub use crate::m8::S;}
pub mod m10 {pub use crate::m9::S;}
pub mod m11 {pub use crate::m10::S;}
pub mod m12 {pub use crate::m11::S;}
pub mod m13 {pub use crate::m12::S;}
pub mod m14 {pub use crate::m13::S;}
pub mod m15 {pub use crate::m14::S;}
pub mod m16 {pub use crate::m15::S;}
pub mod m17 {pub use crate::m16::S;}
pub mod m18 {pub use crate::m17::S;}
pub mod m19 {pub use crate::m18::S;}
pub mod m20 {pub use crate::m19::S;}
pub mod m21 {pub use crate::m20::S;}
pub mod m22 {pub use crate::m21::S;}
pub mod m23 {pub use crate::m22::S;}
pub mod m24 {pub use crate::m23::S;}
