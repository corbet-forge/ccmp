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

    /// Reads a file of the source tree through the path baked in at build time: holds only when the executor
    /// recreated the tree at the root of the build.
    #[test]
    fn the_source_tree_is_where_it_was_built() {
        // the variable `cargo test` sets at run time names the same directory
        assert_eq!(
            std::env::var("CARGO_MANIFEST_DIR").unwrap(),
            env!("CARGO_MANIFEST_DIR")
        );
        let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/greeting.txt");
        assert_eq!(std::fs::read_to_string(p).unwrap(), "fixture data\n");
        // cargo test runs in the package directory
        assert!(std::path::Path::new("data/greeting.txt").is_file());
    }

    /// Left out by the skip list of ccmp's real-build test; fails if it runs.
    #[test]
    fn left_out_by_the_skip_list() {
        assert!(std::env::var_os("HELLO_RUN_THE_SKIPPED").is_none());
    }
}
