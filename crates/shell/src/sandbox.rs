//! The renderer's sandbox (Chromium's `sandbox/linux`), from Linux primitives:
//! - new user, network and IPC namespaces: no network, no System V IPC, no power over the
//!   user's other processes;
//! - no files: every font is mapped into memory first, then opening a file is refused;
//! - a seccomp-bpf filter on every thread: only the system calls a renderer needs. Anything
//!   else kills the process with SIGSYS, which the browser reports as a sandbox violation.

use std::collections::BTreeMap;
use std::io;

use layout::FontSystem;
use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule, TargetArch,
};

/// Set (to anything) to log the system calls the filter would refuse, instead of killing
/// the renderer: how the allowlist is kept up to date (`journalctl -k | grep syscall=`).
const LOG_ENV: &str = "RUSTBROWSER_SECCOMP_LOG";

/// Close every file descriptor but stdin, stdout and stderr: the renderer inherits nothing
/// (it reaches the browser through a socket it connects to by name).
pub fn close_inherited_files() {
    // SAFETY: plain close_range call; nothing in this process uses those descriptors yet.
    unsafe { libc::syscall(libc::SYS_close_range, 3, u32::MAX, 0) };
}

/// Die with the browser, rather than live on as an orphan.
pub fn die_with_parent() {
    // SAFETY: plain prctl call.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
}

/// Leave the browser's user, network and IPC namespaces. The kernel allows this only while
/// the process has one thread.
pub fn unshare() -> io::Result<()> {
    let threads = std::fs::read_dir("/proc/self/task")?.count();
    assert_eq!(
        threads, 1,
        "namespaces must be entered before any thread starts"
    );
    // SAFETY: plain unshare call.
    let flags = libc::CLONE_NEWUSER | libc::CLONE_NEWNET | libc::CLONE_NEWIPC;
    if unsafe { libc::unshare(flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Map every font file now, so the renderer never needs to open one.
pub fn map_fonts(fonts: &mut FontSystem) {
    let db = fonts.db_mut();
    let ids: Vec<_> = db.faces().map(|face| face.id).collect();
    for id in ids {
        // SAFETY: font files are not changed while we run (fontdb's caveat about mappings).
        if unsafe { db.make_shared_face_data(id) }.is_none() {
            db.remove_face(id);
        }
    }
}

/// From here on, every thread may make only the system calls a renderer needs.
pub fn seccomp() -> Result<(), seccompiler::Error> {
    let log = std::env::var_os(LOG_ENV).is_some();
    // The kernel takes the strictest answer of all filters: refusals with an error code
    // come from their own filters, and the allowlist lets those calls through to them.
    let refuse = |calls: &[i64], errno| filter(calls, SeccompAction::Allow, errno);
    // Opening files: the renderer has none it may open.
    let files = refuse(
        &[libc::SYS_open, libc::SYS_openat],
        SeccompAction::Errno(libc::EACCES as u32),
    )?;
    // glibc tries clone3 first and falls back to clone, whose flags a filter can see.
    let clone3 = refuse(
        &[libc::SYS_clone3],
        SeccompAction::Errno(libc::ENOSYS as u32),
    )?;
    let otherwise = if log {
        SeccompAction::Log
    } else {
        SeccompAction::KillProcess
    };
    let allowlist: BpfProgram = SeccompFilter::new(
        allowed()?,
        otherwise,
        SeccompAction::Allow,
        TargetArch::x86_64,
    )?
    .try_into()?;
    for program in [&files, &clone3, &allowlist] {
        seccompiler::apply_filter_all_threads(program)?;
    }
    Ok(())
}

/// A filter with `action` for `calls` and `otherwise` for the rest.
fn filter(
    calls: &[i64],
    otherwise: SeccompAction,
    action: SeccompAction,
) -> Result<BpfProgram, seccompiler::Error> {
    let rules = calls.iter().map(|&call| (call, Vec::new())).collect();
    Ok(SeccompFilter::new(rules, otherwise, action, TargetArch::x86_64)?.try_into()?)
}

/// The renderer's system calls, some only with certain arguments.
fn allowed() -> Result<BTreeMap<i64, Vec<SeccompRule>>, seccompiler::Error> {
    let eq =
        |arg, value| SeccompCondition::new(arg, SeccompCmpArgLen::Dword, SeccompCmpOp::Eq, value);
    let only = |conditions: Vec<SeccompCondition>| SeccompRule::new(conditions);
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> = [
        // Memory, including V8's code pages.
        libc::SYS_brk,
        libc::SYS_mmap,
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_mprotect,
        libc::SYS_madvise,
        // Already-open descriptors: IPC sockets and shared memory.
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_close,
        libc::SYS_fstat,
        libc::SYS_lseek,
        libc::SYS_fcntl,
        libc::SYS_ftruncate,
        libc::SYS_memfd_create,
        libc::SYS_sendmsg,
        libc::SYS_recvmsg,
        libc::SYS_shutdown,
        libc::SYS_poll,
        libc::SYS_ppoll,
        // Threads, signals and time.
        libc::SYS_futex,
        libc::SYS_sched_yield,
        libc::SYS_sched_getaffinity,
        // V8 reads its threads' priorities (by thread id, so any id is allowed).
        // TODO: a PID namespace would hide other processes' ids.
        libc::SYS_sched_getparam,
        libc::SYS_sched_getscheduler,
        libc::SYS_nanosleep,
        libc::SYS_clock_nanosleep,
        libc::SYS_clock_gettime,
        libc::SYS_clock_getres,
        libc::SYS_gettimeofday,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_restart_syscall,
        libc::SYS_set_robust_list,
        libc::SYS_rseq,
        libc::SYS_getrandom,
        libc::SYS_exit,
        libc::SYS_exit_group,
        // Refused by the other filters.
        libc::SYS_open,
        libc::SYS_openat,
        libc::SYS_clone3,
    ]
    .into_iter()
    .map(|call| (call, Vec::new()))
    .collect();
    // New threads, not processes.
    let thread = libc::CLONE_THREAD as u64;
    rules.insert(
        libc::SYS_clone,
        vec![only(vec![SeccompCondition::new(
            0,
            SeccompCmpArgLen::Dword,
            SeccompCmpOp::MaskedEq(thread),
            thread,
        )?])?],
    );
    // Socket pairs for IPC channels, and no other sockets.
    rules.insert(
        libc::SYS_socketpair,
        vec![only(vec![eq(0, libc::AF_UNIX as u64)?])?],
    );
    // send() and recv() on a connected socket (the fragments of large IPC messages, both
    // ways), never with an address.
    for call in [libc::SYS_sendto, libc::SYS_recvfrom] {
        let no_address = SeccompCondition::new(4, SeccompCmpArgLen::Qword, SeccompCmpOp::Eq, 0)?;
        rules.insert(call, vec![only(vec![no_address])?]);
    }
    // Signals only to itself (abort).
    // SAFETY: plain getpid call.
    let pid = unsafe { libc::getpid() } as u64;
    rules.insert(libc::SYS_tgkill, vec![only(vec![eq(0, pid)?])?]);
    // Naming threads and memory.
    rules.insert(
        libc::SYS_prctl,
        [libc::PR_SET_NAME, libc::PR_GET_NAME, libc::PR_SET_VMA]
            .into_iter()
            .map(|option| only(vec![eq(0, option as u64)?]))
            .collect::<Result<_, _>>()?,
    );
    Ok(rules)
}

/// `rustbrowser --sandbox-probe <what>`: sandbox this process as a renderer, then try
/// something a renderer must not do. Prints the result, or dies of SIGSYS.
pub fn probe(what: &str) -> ! {
    let namespaces = unshare();
    println!(
        "namespaces: {}",
        if namespaces.is_ok() { "on" } else { "off" }
    );
    script::init();
    if let Err(e) = seccomp() {
        println!("seccomp: failed ({e})");
        std::process::exit(1);
    }
    // SAFETY: plain system calls with valid arguments.
    let result = match what {
        "open" => std::fs::File::open("/etc/passwd").map(drop),
        "socket" => check(unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) }),
        "execve" => {
            let path = c"/bin/true";
            let argv = [path.as_ptr(), std::ptr::null()];
            let envp = [std::ptr::null()];
            check(unsafe { libc::execve(path.as_ptr(), argv.as_ptr(), envp.as_ptr()) })
        }
        "ptrace" => check(unsafe { libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0) } as i32),
        "fork" => check(unsafe { libc::fork() }),
        _ => {
            println!("unknown probe {what}");
            std::process::exit(2);
        }
    };
    match result {
        Ok(()) => println!("{what}: allowed"),
        Err(e) => println!("{what}: refused ({e})"),
    }
    std::process::exit(0);
}

fn check(result: i32) -> io::Result<()> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
