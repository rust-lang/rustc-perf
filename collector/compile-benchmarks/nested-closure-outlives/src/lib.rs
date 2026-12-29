// Exercise closure lifetime requirements from rust-lang/rust#61324.

fn link<T, F: FnOnce() -> T>(f: F) -> (Option<T>, F) {
    (None, f)
}

macro_rules! nest {
    ($value:expr;) => { $value };
    ($value:expr; @ $($rest:tt)*) => { link(move || nest!($value; $($rest)*)) };
}

pub fn nested_closure_outlives(value: &()) {
    let _ = nest!(value; @ @ @ @ @ @ @ @ @ @);
}
