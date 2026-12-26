//! What the engine asks of the kernel and of the allocator about its memory.

use libc::{PR_SET_THP_DISABLE, c_ulong, prctl};

/// Hands the memory the allocator holds but nothing uses back to the kernel. glibc does this by itself only
/// at the very top of each of its heaps, and the engine's threads have one each. Other C libraries keep less.
pub fn give_back() {
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// The window turns the kernel's 2 MB pages off for itself (`vendor/ui/linux/memory_linux.c`), and every
/// program started from there keeps that: the engine and the player, which stay smaller for it. This
/// gives `command` the computer's own setting back, for a program that isn't Sanguine's.
pub fn as_set_by_the_computer(command: &mut tokio::process::Command) {
    // Only the one call between fork and exec, which the kernel allows there.
    unsafe {
        command.pre_exec(|| {
            prctl(PR_SET_THP_DISABLE, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong);
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_program_that_is_not_ours_gets_huge_pages_back() {
        unsafe { prctl(PR_SET_THP_DISABLE, 1 as c_ulong, 0 as c_ulong, 0 as c_ulong, 0 as c_ulong) };
        let allowed = |status: &[u8]| String::from_utf8_lossy(status).lines().find_map(|l| l.strip_prefix("THP_enabled:").map(|v| v.trim() == "1"));
        let mut kept = tokio::process::Command::new("cat");
        kept.arg("/proc/self/status");
        let mut given_back = tokio::process::Command::new("cat");
        given_back.arg("/proc/self/status");
        as_set_by_the_computer(&mut given_back);
        // A kernel that doesn't say is passed over.
        if let Some(on) = allowed(&kept.output().await.unwrap().stdout) {
            assert!(!on);
            assert_eq!(allowed(&given_back.output().await.unwrap().stdout), Some(true));
        }
    }
}
