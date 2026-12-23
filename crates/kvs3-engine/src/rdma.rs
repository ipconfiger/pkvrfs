//! RDMA GET transport for the RustFS NIXL wire protocol.
//!
//! The NIXL C API is loaded dynamically with dlopen/dlsym so the engine has no
//! build-time dependency on libnixl_capi.so. When the library (or a UCX plugin)
//! is unavailable the transport initialization fails gracefully and the engine
//! keeps using ordinary HTTP GETs.

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::Arc;

use crate::config::EngineConfig;

/// Headers sent (and covered by SigV4) on a RustFS NIXL RDMA GET request.
fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | data[i + 2] as u32;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push(TABLE[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let n = (data[i] as u32) << 16;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push('=');
        out.push('=');
    } else if rem == 2 {
        let n = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(TABLE[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdmaRequestHeaders {
    pub agent: String,
    pub metadata: String,
    pub buffer: String,
}

/// Abstraction over the RDMA request-header provider (real NIXL agent or a
/// test simulator).
pub trait RdmaTransport: Send + Sync {
    fn request_headers(&self, addr: usize, len: usize) -> Result<RdmaRequestHeaders, String>;
}

/// Deferred release bookkeeping for an uncertain RDMA GET.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RdmaRelease {
    pub token: u64,
    pub ready_at_ms: u64,
}

/// Agent config struct matching nixl_capi_agent_config_s in NIXL 1.6.
#[repr(C)]
struct NixlAgentConfigC {
    enable_prog_thread: bool,
    enable_listen_thread: bool,
    listen_port: c_int,
    thread_sync: c_int,
    num_workers: c_uint,
    pthr_delay_us: u64,
    lthr_delay_us: u64,
    capture_telemetry: bool,
}

type CreateConfiguredAgentFn =
    unsafe extern "C" fn(*const c_char, *const NixlAgentConfigC, *mut *mut c_void) -> c_int;
type DestroyFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type GetAvailablePluginsFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
type StringListSizeFn = unsafe extern "C" fn(*mut c_void, *mut usize) -> c_int;
type StringListGetFn = unsafe extern "C" fn(*mut c_void, usize, *mut *const c_char) -> c_int;
type GetLocalMdFn = unsafe extern "C" fn(*mut c_void, *mut *mut c_void, *mut usize) -> c_int;
type GetPluginParamsFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut *mut c_void, *mut *mut c_void) -> c_int;
type CreateBackendFn =
    unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void, *mut *mut c_void) -> c_int;
type CreateOptArgsFn = unsafe extern "C" fn(*mut *mut c_void) -> c_int;
type OptArgsAddBackendFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;
type CreateRegDlistFn = unsafe extern "C" fn(c_int, *mut *mut c_void) -> c_int;
type RegDlistAddDescFn =
    unsafe extern "C" fn(*mut c_void, usize, usize, u64, *const c_void, usize) -> c_int;
type RegisterMemFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> c_int;

struct NixlApi {
    lib: *mut c_void,
    create_configured_agent: CreateConfiguredAgentFn,
    destroy_agent: DestroyFn,
    get_available_plugins: GetAvailablePluginsFn,
    destroy_string_list: DestroyFn,
    string_list_size: StringListSizeFn,
    string_list_get: StringListGetFn,
    get_local_md: GetLocalMdFn,
    get_plugin_params: GetPluginParamsFn,
    destroy_mem_list: DestroyFn,
    destroy_params: DestroyFn,
    create_backend: CreateBackendFn,
    destroy_backend: DestroyFn,
    create_opt_args: CreateOptArgsFn,
    destroy_opt_args: DestroyFn,
    opt_args_add_backend: OptArgsAddBackendFn,
    create_reg_dlist: CreateRegDlistFn,
    destroy_reg_dlist: DestroyFn,
    reg_dlist_add_desc: RegDlistAddDescFn,
    register_mem: RegisterMemFn,
    deregister_mem: RegisterMemFn,
}

impl NixlApi {
    fn load() -> Result<Self, String> {
        let lib_name = CString::new("libnixl_capi.so").map_err(|e| e.to_string())?;
        let lib = unsafe { libc::dlopen(lib_name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if lib.is_null() {
            let detail = unsafe {
                let p = libc::dlerror();
                if p.is_null() {
                    "dlopen failed".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            };
            return Err(format!("cannot load libnixl_capi.so: {detail}"));
        }
        match unsafe { Self::from_lib(lib) } {
            Ok(api) => Ok(api),
            Err(e) => {
                unsafe {
                    libc::dlclose(lib);
                }
                Err(e)
            }
        }
    }

    unsafe fn sym<T: Copy>(lib: *mut c_void, name: &str) -> Result<T, String> {
        let cname = CString::new(name).map_err(|e| e.to_string())?;
        libc::dlerror();
        let p = libc::dlsym(lib, cname.as_ptr());
        if p.is_null() {
            return Err(format!("missing NIXL C API symbol: {name}"));
        }
        if std::mem::size_of::<T>() != std::mem::size_of::<*mut c_void>() {
            return Err(format!("unexpected symbol size for {name}"));
        }
        Ok(std::mem::transmute_copy::<*mut c_void, T>(&p))
    }

    unsafe fn from_lib(lib: *mut c_void) -> Result<Self, String> {
        Ok(Self {
            lib,
            create_configured_agent: Self::sym(lib, "nixl_capi_create_configured_agent")?,
            destroy_agent: Self::sym(lib, "nixl_capi_destroy_agent")?,
            get_available_plugins: Self::sym(lib, "nixl_capi_get_available_plugins")?,
            destroy_string_list: Self::sym(lib, "nixl_capi_destroy_string_list")?,
            string_list_size: Self::sym(lib, "nixl_capi_string_list_size")?,
            string_list_get: Self::sym(lib, "nixl_capi_string_list_get")?,
            get_local_md: Self::sym(lib, "nixl_capi_get_local_md")?,
            get_plugin_params: Self::sym(lib, "nixl_capi_get_plugin_params")?,
            destroy_mem_list: Self::sym(lib, "nixl_capi_destroy_mem_list")?,
            destroy_params: Self::sym(lib, "nixl_capi_destroy_params")?,
            create_backend: Self::sym(lib, "nixl_capi_create_backend")?,
            destroy_backend: Self::sym(lib, "nixl_capi_destroy_backend")?,
            create_opt_args: Self::sym(lib, "nixl_capi_create_opt_args")?,
            destroy_opt_args: Self::sym(lib, "nixl_capi_destroy_opt_args")?,
            opt_args_add_backend: Self::sym(lib, "nixl_capi_opt_args_add_backend")?,
            create_reg_dlist: Self::sym(lib, "nixl_capi_create_reg_dlist")?,
            destroy_reg_dlist: Self::sym(lib, "nixl_capi_destroy_reg_dlist")?,
            reg_dlist_add_desc: Self::sym(lib, "nixl_capi_reg_dlist_add_desc")?,
            register_mem: Self::sym(lib, "nixl_capi_register_mem")?,
            deregister_mem: Self::sym(lib, "nixl_capi_deregister_mem")?,
        })
    }
}

impl Drop for NixlApi {
    fn drop(&mut self) {
        if !self.lib.is_null() {
            unsafe {
                libc::dlclose(self.lib);
            }
            self.lib = ptr::null_mut();
        }
    }
}

#[derive(Default)]
struct InitHandles {
    agent: *mut c_void,
    backend: *mut c_void,
    opt_args: *mut c_void,
    reg_dlist: *mut c_void,
    registered: bool,
}

impl InitHandles {
    unsafe fn cleanup(&mut self, api: &NixlApi) {
        if self.registered && !self.agent.is_null() && !self.reg_dlist.is_null() {
            let _ = (api.deregister_mem)(self.agent, self.reg_dlist, self.opt_args);
        }
        if !self.reg_dlist.is_null() {
            let _ = (api.destroy_reg_dlist)(self.reg_dlist);
            self.reg_dlist = ptr::null_mut();
        }
        if !self.opt_args.is_null() {
            let _ = (api.destroy_opt_args)(self.opt_args);
            self.opt_args = ptr::null_mut();
        }
        if !self.backend.is_null() {
            let _ = (api.destroy_backend)(self.backend);
            self.backend = ptr::null_mut();
        }
        if !self.agent.is_null() {
            let _ = (api.destroy_agent)(self.agent);
            self.agent = ptr::null_mut();
        }
        self.registered = false;
    }

    fn take(&mut self) -> (*mut c_void, *mut c_void, *mut c_void, *mut c_void, bool) {
        let out = (
            self.agent,
            self.backend,
            self.opt_args,
            self.reg_dlist,
            self.registered,
        );
        self.agent = ptr::null_mut();
        self.backend = ptr::null_mut();
        self.opt_args = ptr::null_mut();
        self.reg_dlist = ptr::null_mut();
        self.registered = false;
        out
    }
}

fn agent_name_valid(name: &str) -> bool {
    !name.is_empty() && name.len() <= 128 && name.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn init_nixl(
    api: &NixlApi,
    cname: &CString,
    region_addr: usize,
    region_len: usize,
    h: &mut InitHandles,
) -> Result<String, String> {
    let cfg = NixlAgentConfigC {
        enable_prog_thread: true,
        enable_listen_thread: false,
        listen_port: 0,
        thread_sync: 2, // NIXL_CAPI_THREAD_SYNC_RW
        num_workers: 1,
        pthr_delay_us: 1000,
        lthr_delay_us: 0,
        capture_telemetry: false,
    };
    let mut agent = ptr::null_mut();
    let st = unsafe { (api.create_configured_agent)(cname.as_ptr(), &cfg, &mut agent) };
    if st != 0 || agent.is_null() {
        return Err(format!("nixl create_configured_agent failed (status {st})"));
    }
    h.agent = agent;

    let mut plugins = ptr::null_mut();
    let st = unsafe { (api.get_available_plugins)(h.agent, &mut plugins) };
    if st != 0 || plugins.is_null() {
        return Err(format!("nixl get_available_plugins failed (status {st})"));
    }
    let found = (|| -> Result<Option<CString>, String> {
        let mut size = 0usize;
        let st = unsafe { (api.string_list_size)(plugins, &mut size) };
        if st != 0 {
            return Err(format!("nixl string_list_size failed (status {st})"));
        }
        for i in 0..size {
            let mut p: *const c_char = ptr::null();
            let st = unsafe { (api.string_list_get)(plugins, i, &mut p) };
            if st != 0 || p.is_null() {
                continue;
            }
            let name = unsafe { CStr::from_ptr(p) }.to_string_lossy();
            if name.to_ascii_lowercase().contains("ucx") {
                let c = CString::new(name.as_ref())
                    .map_err(|_| "UCX plugin name contains NUL".to_string())?;
                return Ok(Some(c));
            }
        }
        Ok(None)
    })();
    unsafe {
        let _ = (api.destroy_string_list)(plugins);
    }
    let Some(plugin) = found? else {
        return Err("no UCX plugin available in NIXL agent".into());
    };

    let mut mems = ptr::null_mut();
    let mut params = ptr::null_mut();
    let st = unsafe { (api.get_plugin_params)(h.agent, plugin.as_ptr(), &mut mems, &mut params) };
    if st != 0 {
        unsafe {
            if !mems.is_null() {
                let _ = (api.destroy_mem_list)(mems);
            }
            if !params.is_null() {
                let _ = (api.destroy_params)(params);
            }
        }
        return Err(format!("nixl get_plugin_params failed (status {st})"));
    }
    let mut backend = ptr::null_mut();
    let st = unsafe { (api.create_backend)(h.agent, plugin.as_ptr(), params, &mut backend) };
    unsafe {
        if !mems.is_null() {
            let _ = (api.destroy_mem_list)(mems);
        }
        if !params.is_null() {
            let _ = (api.destroy_params)(params);
        }
    }
    if st != 0 || backend.is_null() {
        return Err(format!("nixl create_backend failed (status {st})"));
    }
    h.backend = backend;

    let mut opt_args = ptr::null_mut();
    let st = unsafe { (api.create_opt_args)(&mut opt_args) };
    if st != 0 || opt_args.is_null() {
        return Err(format!("nixl create_opt_args failed (status {st})"));
    }
    h.opt_args = opt_args;
    let st = unsafe { (api.opt_args_add_backend)(h.opt_args, h.backend) };
    if st != 0 {
        return Err(format!("nixl opt_args_add_backend failed (status {st})"));
    }

    let mut reg_dlist = ptr::null_mut();
    let st = unsafe { (api.create_reg_dlist)(0, &mut reg_dlist) }; // 0 = DRAM
    if st != 0 || reg_dlist.is_null() {
        return Err(format!("nixl create_reg_dlist failed (status {st})"));
    }
    h.reg_dlist = reg_dlist;
    // NIXL 1.6 wrapper.h takes (dlist, addr, len, dev_id, metadata, metadata_len).
    let st = unsafe {
        (api.reg_dlist_add_desc)(h.reg_dlist, region_addr, region_len, 0, ptr::null(), 0)
    };
    if st != 0 {
        return Err(format!("nixl reg_dlist_add_desc failed (status {st})"));
    }
    let st = unsafe { (api.register_mem)(h.agent, h.reg_dlist, h.opt_args) };
    if st != 0 {
        return Err(format!("nixl register_mem failed (status {st})"));
    }
    h.registered = true;

    let mut data = ptr::null_mut();
    let mut len = 0usize;
    let st = unsafe { (api.get_local_md)(h.agent, &mut data, &mut len) };
    if st != 0 {
        return Err(format!("nixl get_local_md failed (status {st})"));
    }
    let metadata: Vec<u8> = if data.is_null() || len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(data as *const u8, len).to_vec() }
    };
    if !data.is_null() {
        unsafe {
            libc::free(data);
        }
    }
    Ok(base64_encode(&metadata))
}

/// Real NIXL-backed RDMA transport. Owns one NIXL agent with a UCX backend and
/// the slot region registered as a single DRAM memory descriptor.
pub struct NixlRdmaTransport {
    api: NixlApi,
    agent: *mut c_void,
    backend: *mut c_void,
    opt_args: *mut c_void,
    reg_dlist: *mut c_void,
    registered: bool,
    agent_name: String,
    /// Pre-encoded once at transport initialization so request_headers avoids
    /// repeated base64 work. RustFS NIXL S3-over-RDMA is server-initiated:
    /// the client has no NIXL transfer descriptor/batch completion API to
    /// submit, so headers only describe the registered slot range.
    metadata_b64: String,
    region_addr: usize,
    region_len: usize,
}

unsafe impl Send for NixlRdmaTransport {}
unsafe impl Sync for NixlRdmaTransport {}

impl NixlRdmaTransport {
    pub fn new(agent_name: &str, region_addr: usize, region_len: usize) -> Result<Self, String> {
        if !agent_name_valid(agent_name) {
            return Err(
                "RDMA agent name must be non-empty printable ASCII of at most 128 bytes".into(),
            );
        }
        if region_len == 0 {
            return Err("RDMA slot region must be non-empty".into());
        }
        let cname = CString::new(agent_name).map_err(|_| "agent name contains NUL".to_string())?;
        let api = NixlApi::load()?;
        let mut handles = InitHandles::default();
        let metadata_b64 = match init_nixl(&api, &cname, region_addr, region_len, &mut handles) {
            Ok(md) => md,
            Err(e) => {
                unsafe {
                    handles.cleanup(&api);
                }
                return Err(e);
            }
        };
        let (agent, backend, opt_args, reg_dlist, registered) = handles.take();
        Ok(Self {
            api,
            agent,
            backend,
            opt_args,
            reg_dlist,
            registered,
            agent_name: agent_name.to_string(),
            metadata_b64,
            region_addr,
            region_len,
        })
    }
}

impl RdmaTransport for NixlRdmaTransport {
    fn request_headers(&self, addr: usize, len: usize) -> Result<RdmaRequestHeaders, String> {
        let region_end = self.region_addr.saturating_add(self.region_len);
        let end = addr
            .checked_add(len)
            .ok_or_else(|| "RDMA buffer range overflow".to_string())?;
        if len == 0 || addr < self.region_addr || end > region_end {
            return Err(format!(
                "RDMA address range 0x{addr:x}+{len} outside registered region"
            ));
        }
        Ok(RdmaRequestHeaders {
            agent: self.agent_name.clone(),
            metadata: self.metadata_b64.clone(),
            buffer: format!("dram:0:0x{addr:x}:{len}"),
        })
    }
}

impl Drop for NixlRdmaTransport {
    fn drop(&mut self) {
        let mut h = InitHandles {
            agent: self.agent,
            backend: self.backend,
            opt_args: self.opt_args,
            reg_dlist: self.reg_dlist,
            registered: self.registered,
        };
        unsafe {
            h.cleanup(&self.api);
        }
    }
}

/// Test transport producing deterministic RustFS NIXL request headers without
/// any RDMA hardware or NIXL library. Tests can override the agent/metadata or
/// force header generation failure.
#[derive(Debug, Clone)]
pub struct SimulatedRdmaTransport {
    pub agent: String,
    pub metadata: String,
    pub buffer_override: Option<String>,
    pub fail: bool,
}

impl Default for SimulatedRdmaTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatedRdmaTransport {
    pub fn new() -> Self {
        Self {
            agent: "sim".to_string(),
            metadata: base64_encode(b"sim-md"),
            buffer_override: None,
            fail: false,
        }
    }

    pub fn failing() -> Self {
        Self {
            fail: true,
            ..Self::new()
        }
    }
}

impl RdmaTransport for SimulatedRdmaTransport {
    fn request_headers(&self, addr: usize, len: usize) -> Result<RdmaRequestHeaders, String> {
        if self.fail {
            return Err("simulated RDMA transport failure".into());
        }
        Ok(RdmaRequestHeaders {
            agent: self.agent.clone(),
            metadata: self.metadata.clone(),
            buffer: self
                .buffer_override
                .clone()
                .unwrap_or_else(|| format!("dram:0:0x{addr:x}:{len}")),
        })
    }
}

pub fn default_agent_name(instance_id: &str) -> String {
    let mut name = String::with_capacity(128);
    name.push_str("kvs3-");
    for ch in instance_id.chars() {
        let c = if ch.is_ascii() && !ch.is_ascii_control() {
            ch
        } else {
            '_'
        };
        if name.len() + c.len_utf8() > 128 {
            break;
        }
        name.push(c);
    }
    name
}

/// Build the RDMA transport for an engine configuration. Disabled returns None;
/// enabled but unavailable logs a warning and returns None (fail-open HTTP).
pub fn create_transport(
    cfg: &EngineConfig,
    region_addr: usize,
    region_len: usize,
) -> Option<Arc<dyn RdmaTransport>> {
    if cfg.rdma.resolved_mode == crate::config::TransportMode::Http {
        return None;
    }
    let name = match &cfg.rdma.agent_name {
        Some(n) => n.clone(),
        None => default_agent_name(&cfg.instance_id),
    };
    match NixlRdmaTransport::new(&name, region_addr, region_len) {
        Ok(t) => Some(Arc::new(t)),
        Err(e) => {
            eprintln!("kvs3-engine: NIXL RDMA unavailable ({e}); falling back to HTTP GET");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_encoding_matches_standard_padding() {
        assert_eq!(base64_encode(b"sim-md"), "c2ltLW1k");
        assert_eq!(base64_encode(b"a"), "YQ==");
        assert_eq!(base64_encode(b"ab"), "YWI=");
        assert_eq!(base64_encode(b"abc"), "YWJj");
        assert_eq!(base64_encode(b""), "");
    }

    #[test]
    fn simulated_transport_formats_headers_and_can_fail() {
        let t = SimulatedRdmaTransport::new();
        assert_eq!(t.agent, "sim");
        assert_eq!(t.metadata, "c2ltLW1k");
        let h = t.request_headers(0x1234, 64).unwrap();
        assert_eq!(h.agent, "sim");
        assert_eq!(h.metadata, "c2ltLW1k");
        assert_eq!(h.buffer, "dram:0:0x1234:64");
        let mut custom = SimulatedRdmaTransport::new();
        custom.buffer_override = Some("dram:1:0x0:0".into());
        assert_eq!(custom.request_headers(1, 2).unwrap().buffer, "dram:1:0x0:0");
        let failing = SimulatedRdmaTransport::failing();
        assert!(failing.request_headers(1, 2).is_err());
    }

    #[test]
    fn default_agent_name_is_sanitized_and_truncated() {
        assert_eq!(default_agent_name("abc"), "kvs3-abc");
        let long = "x".repeat(200);
        let n = default_agent_name(&long);
        assert_eq!(n.len(), 128);
        assert!(n.starts_with("kvs3-"));
        let weird = default_agent_name("a\u{4e2d}b\nc");
        assert!(weird.bytes().all(|b| (0x20..=0x7e).contains(&b)));
        assert!(agent_name_valid(&weird));
        assert!(!agent_name_valid(""));
        assert!(!agent_name_valid(&"x".repeat(129)));
        assert!(!agent_name_valid("bad\nname"));
        assert!(!agent_name_valid("\u{4e2d}"));
    }

    #[test]
    fn create_transport_disabled_and_missing_library_fail_open() {
        let mut cfg = crate::config::EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","instance_id":"inst-x"}"#,
            64,
        )
        .unwrap();
        assert!(create_transport(&cfg, 0x1000, 64).is_none());
        // mode=http never initializes NIXL even if legacy enabled=true.
        let http_cfg = crate::config::EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","instance_id":"inst-x","rdma":{"mode":"http","enabled":true,"require":true}}"#,
            64,
        )
        .unwrap();
        assert_eq!(
            http_cfg.rdma.resolved_mode,
            crate::config::TransportMode::Http
        );
        assert!(create_transport(&http_cfg, 0x1000, 64).is_none());
        cfg = crate::config::EngineConfig::parse(
            r#"{"endpoints":["http://127.0.0.1:1"],"bucket":"kv-tier1","instance_id":"inst-x","rdma":{"enabled":true}}"#,
            64,
        )
        .unwrap();
        assert_eq!(cfg.rdma.resolved_mode, crate::config::TransportMode::Rdma);
        // On hosts without libnixl_capi.so initialization fails and falls back
        // to HTTP; when the library is present we only verify no panic/abort.
        if NixlRdmaTransport::new("kvs3-test", 0x1000, 64).is_err() {
            assert!(create_transport(&cfg, 0x1000, 64).is_none());
        }
        // Invalid name / empty region are rejected before dlopen.
        assert!(NixlRdmaTransport::new("", 0x1000, 64).is_err());
        assert!(NixlRdmaTransport::new("ok", 0x1000, 0).is_err());
    }
}
