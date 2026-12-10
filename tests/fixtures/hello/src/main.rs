//! The fixture of ccmp's real-build test: a binary that links a system framework on macOS (so the SDK is needed
//! for the link) and carries a value baked in per target (so per-target environment reaches the build).

#[cfg(target_os = "macos")]
#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    fn CFAbsoluteTimeGetCurrent() -> f64;
}

#[cfg(target_os = "macos")]
fn now() -> f64 {
    // SAFETY: a CoreFoundation function without arguments or preconditions.
    unsafe { CFAbsoluteTimeGetCurrent() }
}

#[cfg(not(target_os = "macos"))]
fn now() -> f64 {
    0.0
}

fn main() {
    println!("hello {} {}", option_env!("HELLO_VARIANT").unwrap_or("plain"), now() >= 0.0);
}

#[cfg(test)]
mod tests {
    #[test]
    fn time_is_not_negative() {
        assert!(super::now() >= 0.0);
    }
}
