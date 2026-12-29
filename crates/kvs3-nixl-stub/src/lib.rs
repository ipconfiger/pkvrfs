//! NIXL C ABI stub for EN-21 tests.
//!
//! Exports the 20 symbols loaded by crates/kvs3-engine/src/rdma.rs.  Uses only
//! std + libc extern declarations so it builds standalone without root Cargo
//! edits.  A plan file next to the shared library (dladdr) can inject return
//! codes line-by-line: `symbol_name=return_code`.  Every call is appended to
//! `nixl_stub_calls.log` in the same directory for pairing assertions.
#![allow(clippy::missing_safety_doc)]
use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

#[repr(C)]
pub struct AgentConfigC {
    enable_prog_thread: bool,
    enable_listen_thread: bool,
    listen_port: c_int,
    thread_sync: c_int,
    num_workers: c_uint,
    pthr_delay_us: u64,
    lthr_delay_us: u64,
    capture_telemetry: bool,
}

extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn prctl(option: c_int, ...) -> c_int;
}
const PR_SET_PTRACER: c_int = 0x59616d61;
const PR_SET_PTRACER_ANY: usize = !0usize;

#[repr(C)]
struct DlInfo {
    dli_fname: *const c_char,
    dli_fbase: *mut c_void,
    dli_sname: *const c_char,
    dli_saddr: *mut c_void,
}
extern "C" {
    fn dladdr(addr: *const c_void, info: *mut DlInfo) -> c_int;
}

fn override_dir() -> &'static Mutex<Option<PathBuf>> {
    static D: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(None))
}

/// Test hook: force plan/log directory instead of dladdr-resolved library dir.
pub fn set_stub_dir_for_tests(dir: Option<PathBuf>) {
    *override_dir().lock().unwrap() = dir;
}

fn library_dir() -> PathBuf {
    if let Some(dir) = override_dir().lock().unwrap().clone() {
        return dir;
    }
    let mut info = DlInfo {
        dli_fname: std::ptr::null(),
        dli_fbase: std::ptr::null_mut(),
        dli_sname: std::ptr::null(),
        dli_saddr: std::ptr::null_mut(),
    };
    unsafe {
        let ok = dladdr(create_agent_ptr() as *const c_void, &mut info);
        if ok != 0 && !info.dli_fname.is_null() {
            let s = CStr::from_ptr(info.dli_fname).to_string_lossy().to_string();
            if let Some(p) = Path::new(&s).parent() {
                return p.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn create_agent_ptr() -> *const () {
    nixl_capi_create_configured_agent as *const ()
}

fn parse_plan(text: &str) -> HashMap<String, c_int> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            if let Ok(rc) = v.trim().parse::<c_int>() {
                out.insert(k.trim().to_string(), rc);
            }
        }
    }
    out
}

fn plan_map() -> HashMap<String, c_int> {
    let dir = library_dir();
    for name in ["nixl_stub_plan.txt", "nixl_stub_plan.json"] {
        if let Ok(text) = std::fs::read_to_string(dir.join(name)) {
            return parse_plan(&text);
        }
    }
    HashMap::new()
}

fn log_call(op: &str) {
    let dir = library_dir();
    let _ = std::fs::create_dir_all(&dir);
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("nixl_stub_calls.log"))
    {
        let _ = writeln!(f, "{op}");
    }
}

fn begin(op: &str) -> Option<c_int> {
    log_call(op);
    plan_map().get(op).copied()
}

struct Agent {
    name: String,
    regions: Vec<(usize, usize)>,
}

struct StringList {
    items: Vec<CString>,
}

struct Backend;

struct RegDlist {
    descs: Vec<(usize, usize)>,
}

struct Dummy;
fn boxed(_: Dummy) -> *mut c_void {
    Box::into_raw(Box::new(Dummy)) as *mut c_void
}
unsafe fn free_box(ptr: *mut c_void) {
    if !ptr.is_null() {
        drop(Box::from_raw(ptr as *mut Dummy));
    }
}

unsafe fn cstr_arg(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    CStr::from_ptr(p).to_string_lossy().to_string()
}

fn alloc_bytes(bytes: &[u8]) -> *mut c_void {
    unsafe {
        let p = malloc(bytes.len().max(1));
        if !p.is_null() && !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), p as *mut u8, bytes.len());
        }
        p
    }
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_create_configured_agent(
    name: *const c_char,
    _cfg: *const AgentConfigC,
    out: *mut *mut c_void,
) -> c_int {
    if let Some(rc) = begin("create_configured_agent") {
        return rc;
    }
    let _ = prctl(PR_SET_PTRACER, PR_SET_PTRACER_ANY);
    let agent = Agent {
        name: cstr_arg(name),
        regions: Vec::new(),
    };
    if !out.is_null() {
        *out = Box::into_raw(Box::new(agent)) as *mut c_void;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_agent(agent: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_agent") {
        return rc;
    }
    if !agent.is_null() {
        drop(Box::from_raw(agent as *mut Agent));
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_get_available_plugins(
    _agent: *mut c_void,
    out: *mut *mut c_void,
) -> c_int {
    if let Some(rc) = begin("get_available_plugins") {
        return rc;
    }
    if !out.is_null() {
        let list = StringList {
            items: vec![CString::new("UCX").unwrap()],
        };
        *out = Box::into_raw(Box::new(list)) as *mut c_void;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_string_list(list: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_string_list") {
        return rc;
    }
    if !list.is_null() {
        drop(Box::from_raw(list as *mut StringList));
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_string_list_size(list: *mut c_void, out: *mut usize) -> c_int {
    if let Some(rc) = begin("string_list_size") {
        return rc;
    }
    if !list.is_null() && !out.is_null() {
        *out = (*(list as *mut StringList)).items.len();
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_string_list_get(
    list: *mut c_void,
    idx: usize,
    out: *mut *const c_char,
) -> c_int {
    if let Some(rc) = begin("string_list_get") {
        return rc;
    }
    if !list.is_null() && !out.is_null() {
        let l = &*(list as *mut StringList);
        if let Some(item) = l.items.get(idx) {
            *out = item.as_ptr();
        }
    }
    0
}

fn metadata_json(agent: &Agent) -> String {
    let regs: Vec<String> = agent
        .regions
        .iter()
        .map(|(a, l)| format!("[{a},{l}]"))
        .collect();
    format!(
        "{{\"stub\":1,\"pid\":{},\"name\":\"{}\",\"regions\":[{}]}}",
        std::process::id(),
        agent.name.replace('"', ""),
        regs.join(",")
    )
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_get_local_md(
    agent: *mut c_void,
    data: *mut *mut c_void,
    len: *mut usize,
) -> c_int {
    if let Some(rc) = begin("get_local_md") {
        return rc;
    }
    if agent.is_null() || data.is_null() || len.is_null() {
        return 1;
    }
    let md = metadata_json(&*(agent as *mut Agent));
    let bytes = md.as_bytes();
    *data = alloc_bytes(bytes);
    *len = bytes.len();
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_get_plugin_params(
    _agent: *mut c_void,
    _plugin: *const c_char,
    out1: *mut *mut c_void,
    out2: *mut *mut c_void,
) -> c_int {
    if let Some(rc) = begin("get_plugin_params") {
        return rc;
    }
    if !out1.is_null() {
        *out1 = boxed(Dummy);
    }
    if !out2.is_null() {
        *out2 = boxed(Dummy);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_mem_list(p: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_mem_list") {
        return rc;
    }
    free_box(p);
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_params(p: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_params") {
        return rc;
    }
    free_box(p);
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_create_backend(
    _agent: *mut c_void,
    name: *const c_char,
    _params: *mut c_void,
    out: *mut *mut c_void,
) -> c_int {
    if let Some(rc) = begin("create_backend") {
        return rc;
    }
    if !out.is_null() {
        let _ = name;
        *out = Box::into_raw(Box::new(Backend)) as *mut c_void;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_backend(backend: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_backend") {
        return rc;
    }
    if !backend.is_null() {
        drop(Box::from_raw(backend as *mut Backend));
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_create_opt_args(out: *mut *mut c_void) -> c_int {
    if let Some(rc) = begin("create_opt_args") {
        return rc;
    }
    if !out.is_null() {
        *out = boxed(Dummy);
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_opt_args(p: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_opt_args") {
        return rc;
    }
    free_box(p);
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_opt_args_add_backend(
    _args: *mut c_void,
    _backend: *mut c_void,
) -> c_int {
    if let Some(rc) = begin("opt_args_add_backend") {
        return rc;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_create_reg_dlist(_count: c_int, out: *mut *mut c_void) -> c_int {
    if let Some(rc) = begin("create_reg_dlist") {
        return rc;
    }
    if !out.is_null() {
        let d = RegDlist { descs: Vec::new() };
        *out = Box::into_raw(Box::new(d)) as *mut c_void;
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_destroy_reg_dlist(dlist: *mut c_void) -> c_int {
    if let Some(rc) = begin("destroy_reg_dlist") {
        return rc;
    }
    if !dlist.is_null() {
        drop(Box::from_raw(dlist as *mut RegDlist));
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_reg_dlist_add_desc(
    dlist: *mut c_void,
    addr: usize,
    len: usize,
    _dev_id: u64,
    _dev: *const c_void,
    _meta: usize,
) -> c_int {
    if let Some(rc) = begin("reg_dlist_add_desc") {
        return rc;
    }
    if !dlist.is_null() {
        (*(dlist as *mut RegDlist)).descs.push((addr, len));
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_register_mem(
    agent: *mut c_void,
    dlist: *mut c_void,
    _backend: *mut c_void,
) -> c_int {
    if let Some(rc) = begin("register_mem") {
        return rc;
    }
    if !agent.is_null() && !dlist.is_null() {
        let a = &mut *(agent as *mut Agent);
        let d = &*(dlist as *mut RegDlist);
        a.regions.extend(d.descs.iter().copied());
    }
    0
}

#[no_mangle]
pub unsafe extern "C" fn nixl_capi_deregister_mem(
    agent: *mut c_void,
    dlist: *mut c_void,
    _backend: *mut c_void,
) -> c_int {
    if let Some(rc) = begin("deregister_mem") {
        return rc;
    }
    if !agent.is_null() && !dlist.is_null() {
        let a = &mut *(agent as *mut Agent);
        let d = &*(dlist as *mut RegDlist);
        for desc in &d.descs {
            if let Some(pos) = a.regions.iter().position(|r| r == desc) {
                a.regions.remove(pos);
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_parser_injects_errors_and_logs_pairing() {
        let dir = std::env::temp_dir().join(format!("nixl-stub-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("nixl_stub_plan.txt"), "create_backend=7\n").unwrap();
        set_stub_dir_for_tests(Some(dir.clone()));
        unsafe {
            let mut agent: *mut c_void = std::ptr::null_mut();
            let name = CString::new("test").unwrap();
            assert_eq!(
                nixl_capi_create_configured_agent(name.as_ptr(), std::ptr::null(), &mut agent),
                0
            );
            assert!(!agent.is_null());
            let mut backend: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                nixl_capi_create_backend(agent, name.as_ptr(), std::ptr::null_mut(), &mut backend),
                7
            );
            let mut dlist: *mut c_void = std::ptr::null_mut();
            assert_eq!(nixl_capi_create_reg_dlist(1, &mut dlist), 0);
            nixl_capi_reg_dlist_add_desc(dlist, 0x1000, 0x2000, 0, std::ptr::null(), 0);
            assert_eq!(
                nixl_capi_register_mem(agent, dlist, std::ptr::null_mut()),
                0
            );
            let mut md: *mut c_void = std::ptr::null_mut();
            let mut len: usize = 0;
            assert_eq!(nixl_capi_get_local_md(agent, &mut md, &mut len), 0);
            let bytes = std::slice::from_raw_parts(md as *const u8, len);
            let text = String::from_utf8_lossy(bytes);
            assert!(text.contains("\"regions\":[[4096,8192]]"), "{text}");
            assert_eq!(
                nixl_capi_deregister_mem(agent, dlist, std::ptr::null_mut()),
                0
            );
            assert_eq!(nixl_capi_destroy_agent(agent), 0);
        }
        let log = std::fs::read_to_string(dir.join("nixl_stub_calls.log")).unwrap();
        for line in [
            "create_configured_agent",
            "create_backend",
            "register_mem",
            "deregister_mem",
            "destroy_agent",
        ] {
            assert!(log.contains(line), "{line} missing in {log}");
        }
        set_stub_dir_for_tests(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_twenty_symbols_are_exported() {
        let ptrs: [*const (); 20] = [
            nixl_capi_create_configured_agent as *const (),
            nixl_capi_destroy_agent as *const (),
            nixl_capi_get_available_plugins as *const (),
            nixl_capi_destroy_string_list as *const (),
            nixl_capi_string_list_size as *const (),
            nixl_capi_string_list_get as *const (),
            nixl_capi_get_local_md as *const (),
            nixl_capi_get_plugin_params as *const (),
            nixl_capi_destroy_mem_list as *const (),
            nixl_capi_destroy_params as *const (),
            nixl_capi_create_backend as *const (),
            nixl_capi_destroy_backend as *const (),
            nixl_capi_create_opt_args as *const (),
            nixl_capi_destroy_opt_args as *const (),
            nixl_capi_opt_args_add_backend as *const (),
            nixl_capi_create_reg_dlist as *const (),
            nixl_capi_destroy_reg_dlist as *const (),
            nixl_capi_reg_dlist_add_desc as *const (),
            nixl_capi_register_mem as *const (),
            nixl_capi_deregister_mem as *const (),
        ];
        assert!(ptrs.iter().all(|p| !p.is_null()));
    }
}
