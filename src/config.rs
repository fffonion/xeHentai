//! Configuration: one-time regex import of the legacy `config.py`, and
//! `config.rss` loading/saving through the RustScript SDK.
//!
//! `config.rss` is the only configuration file the application reads once it
//! exists. The legacy Python file is never parsed as Python and never written.

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use regex::Regex;
use vm::{
    CompileSourceFileOptions, HostApiBuilder, HostApiCatalog, HostFunctionRegistry,
    HostStructField, HostStructSchema, HostTypeSchema, SourceFlavor, Value, VmStatus,
    catalog_named_struct_schemas, compile_source_with_flavor_and_options,
};

pub const CONFIG_FILE: &str = "config.rss";
pub const LEGACY_CONFIG_FILE: &str = "config.py";

/// Resolve the configured log path against the configuration base exactly once.
/// Both the App's logger reopen and the pre-App startup controller use this, so
/// an activation logged before the business App exists lands in the same file.
pub fn resolve_log_path(base: &Path, log_path: &str) -> PathBuf {
    let log_path = Path::new(log_path);
    if log_path.is_absolute() {
        log_path.to_path_buf()
    } else {
        base.join(log_path)
    }
}
pub const MAX_IMPORT_BYTES: usize = 1024 * 1024;

static STAGE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub daemon: bool,
    pub dir: String,
    pub download_ori: bool,
    pub jpn_title: bool,
    pub rename_ori: bool,
    pub proxy: Vec<String>,
    pub proxy_image: bool,
    pub proxy_image_only: bool,
    pub rpc_interface: String,
    pub rpc_port: Option<i64>,
    pub rpc_secret: Option<String>,
    pub rpc_open_browser: bool,
    pub make_archive: bool,
    pub download_range: Option<Vec<[i64; 2]>>,
    pub scan_thread_cnt: i64,
    pub download_thread_cnt: i64,
    pub download_timeout: i64,
    pub ignored_errors: Vec<i64>,
    pub log_path: String,
    pub log_verbose: i64,
    pub save_tasks: bool,
    pub delete_task_files: bool,
    pub low_speed_threshold: i64,
    pub auto_update: String,
    pub update_beta_channel: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            daemon: false,
            dir: ".".into(),
            download_ori: false,
            jpn_title: true,
            rename_ori: false,
            proxy: Vec::new(),
            proxy_image: true,
            proxy_image_only: false,
            rpc_interface: "localhost".into(),
            rpc_port: None,
            rpc_secret: None,
            rpc_open_browser: true,
            make_archive: false,
            download_range: None,
            scan_thread_cnt: 1,
            download_thread_cnt: 5,
            download_timeout: 10,
            ignored_errors: Vec::new(),
            log_path: "eh.log".into(),
            log_verbose: 2,
            save_tasks: false,
            delete_task_files: false,
            low_speed_threshold: 10,
            auto_update: "download".into(),
            update_beta_channel: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A complete `config.rss` was loaded.
    Rss,
    /// `config.py` was imported and a new `config.rss` was written.
    ImportedPython,
    /// No configuration existed; defaults were written to `config.rss`.
    Defaults,
}

#[derive(Clone, Debug)]
pub struct Loaded {
    pub config: Config,
    // Provenance of the loaded configuration. Kept for callers/tests that
    // inspect where the values came from; the startup no longer prints it.
    #[allow(dead_code)]
    pub origin: Origin,
    #[allow(dead_code)]
    pub path: PathBuf,
}

#[derive(Debug)]
pub enum ConfigError {
    Io {
        path: PathBuf,
        message: String,
    },
    TooLarge {
        path: PathBuf,
        limit: usize,
    },
    RootUnavailable {
        path: PathBuf,
    },
    UnknownKey {
        line: usize,
        key: String,
    },
    InvalidValue {
        line: usize,
        key: String,
        detail: String,
    },
    Unterminated {
        line: usize,
        what: &'static str,
    },
    Range {
        key: &'static str,
        value: String,
    },
    RssCompile(String),
    RssRuntime(String),
    RssDenied(String),
    RssShape(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io { path, message } => write!(f, "{}: {message}", path.display()),
            Self::TooLarge { path, limit } => {
                write!(f, "{}: input exceeds {limit} bytes", path.display())
            }
            Self::RootUnavailable { path } => {
                write!(
                    f,
                    "{}: configuration root is not a writable directory",
                    path.display()
                )
            }
            Self::UnknownKey { line, key } => write!(f, "line {line}: unknown config key '{key}'"),
            Self::InvalidValue { line, key, detail } => {
                write!(f, "line {line}: invalid value for '{key}': {detail}")
            }
            Self::Unterminated { line, what } => {
                write!(f, "line {line}: unterminated {what}")
            }
            Self::Range { key, value } => write!(f, "'{key}' is out of range: {value}"),
            Self::RssCompile(message) => write!(f, "config.rss compile error: {message}"),
            Self::RssRuntime(message) => write!(f, "config.rss runtime error: {message}"),
            Self::RssDenied(message) => {
                write!(
                    f,
                    "config.rss capability denied before execution: {message}"
                )
            }
            Self::RssShape(message) => write!(f, "config.rss shape error: {message}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    fn io(path: &Path, error: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            message: error.to_string(),
        }
    }
}

/// Test-visible read boundary. Production always uses [`DiskSource`].
pub trait ConfigSource {
    fn is_file(&self, path: &Path) -> bool;
    /// `limit` applies to the legacy import only; `config.rss` is not capped.
    fn read(&self, path: &Path, limit: Option<usize>) -> Result<String, ConfigError>;
}

pub struct DiskSource;

impl ConfigSource for DiskSource {
    fn is_file(&self, path: &Path) -> bool {
        path.is_file()
    }

    fn read(&self, path: &Path, limit: Option<usize>) -> Result<String, ConfigError> {
        read_text(path, limit)
    }
}

fn read_text(path: &Path, limit: Option<usize>) -> Result<String, ConfigError> {
    let mut file = File::open(path).map_err(|error| ConfigError::io(path, error))?;
    let mut bytes = Vec::new();
    match limit {
        Some(limit) => {
            let metadata = fs::metadata(path).map_err(|error| ConfigError::io(path, error))?;
            if metadata.len() > limit as u64 {
                return Err(ConfigError::TooLarge {
                    path: path.to_path_buf(),
                    limit,
                });
            }
            file.take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|error| ConfigError::io(path, error))?;
            if bytes.len() > limit {
                return Err(ConfigError::TooLarge {
                    path: path.to_path_buf(),
                    limit,
                });
            }
        }
        None => {
            file.read_to_end(&mut bytes)
                .map_err(|error| ConfigError::io(path, error))?;
        }
    }
    String::from_utf8(bytes).map_err(|error| ConfigError::Io {
        path: path.to_path_buf(),
        message: format!("input is not valid UTF-8: {error}"),
    })
}

/// The named struct a configuration module may annotate against.
///
/// The shape lives here, not in `config.rss`: a configuration file only carries
/// values.
const CONFIG_STRUCT: &str = "Config";

/// How one configuration field is shaped, parsed, stored and rendered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldKind {
    Bool,
    Int,
    Text,
    TextList,
    IntList,
    RangeList,
}

/// One configuration field's value, independent of its Rust storage.
#[derive(Clone, Debug, PartialEq)]
enum FieldValue {
    Bool(bool),
    Int(i64),
    Text(String),
    TextList(Vec<String>),
    IntList(Vec<i64>),
    RangeList(Vec<[i64; 2]>),
    /// Stored as `Option<_>` in [`Config`] and not set.
    Unset,
}

/// One row of the single configuration field table.
///
/// The table drives everything that touches a field name: the host struct the
/// compiler installs, `config.rss` decoding and encoding, the field inventory
/// used to reject unknown keys, and the packaged example file.
struct FieldSpec {
    name: &'static str,
    kind: FieldKind,
    /// Stored as `Option<_>`; an absent key means "not set".
    optional: bool,
    read: fn(&Config) -> FieldValue,
    write: fn(&mut Config, FieldValue),
}

fn unwrap_bool(value: FieldValue) -> bool {
    match value {
        FieldValue::Bool(value) => value,
        other => panic!("field table wrote {other:?} into a bool field"),
    }
}

fn unwrap_int(value: FieldValue) -> i64 {
    match value {
        FieldValue::Int(value) => value,
        other => panic!("field table wrote {other:?} into an int field"),
    }
}

fn unwrap_text(value: FieldValue) -> String {
    match value {
        FieldValue::Text(value) => value,
        other => panic!("field table wrote {other:?} into a text field"),
    }
}

fn unwrap_text_list(value: FieldValue) -> Vec<String> {
    match value {
        FieldValue::TextList(value) => value,
        other => panic!("field table wrote {other:?} into a text list field"),
    }
}

fn unwrap_int_list(value: FieldValue) -> Vec<i64> {
    match value {
        FieldValue::IntList(value) => value,
        other => panic!("field table wrote {other:?} into an int list field"),
    }
}

fn unwrap_range_list(value: FieldValue) -> Vec<[i64; 2]> {
    match value {
        FieldValue::RangeList(value) => value,
        other => panic!("field table wrote {other:?} into a range list field"),
    }
}

fn unwrap_optional_int(value: FieldValue) -> Option<i64> {
    match value {
        FieldValue::Unset => None,
        other => Some(unwrap_int(other)),
    }
}

fn unwrap_optional_text(value: FieldValue) -> Option<String> {
    match value {
        FieldValue::Unset => None,
        other => Some(unwrap_text(other)),
    }
}

fn unwrap_optional_range_list(value: FieldValue) -> Option<Vec<[i64; 2]>> {
    match value {
        FieldValue::Unset => None,
        other => Some(unwrap_range_list(other)),
    }
}

const FIELD_SPECS: [FieldSpec; 25] = [
    FieldSpec {
        name: "daemon",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.daemon),
        write: |config: &mut Config, value: FieldValue| config.daemon = unwrap_bool(value),
    },
    FieldSpec {
        name: "dir",
        kind: FieldKind::Text,
        optional: false,
        read: |config: &Config| FieldValue::Text(config.dir.clone()),
        write: |config: &mut Config, value: FieldValue| config.dir = unwrap_text(value),
    },
    FieldSpec {
        name: "download_ori",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.download_ori),
        write: |config: &mut Config, value: FieldValue| config.download_ori = unwrap_bool(value),
    },
    FieldSpec {
        name: "jpn_title",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.jpn_title),
        write: |config: &mut Config, value: FieldValue| config.jpn_title = unwrap_bool(value),
    },
    FieldSpec {
        name: "rename_ori",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.rename_ori),
        write: |config: &mut Config, value: FieldValue| config.rename_ori = unwrap_bool(value),
    },
    FieldSpec {
        name: "proxy",
        kind: FieldKind::TextList,
        optional: false,
        read: |config: &Config| FieldValue::TextList(config.proxy.clone()),
        write: |config: &mut Config, value: FieldValue| config.proxy = unwrap_text_list(value),
    },
    FieldSpec {
        name: "proxy_image",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.proxy_image),
        write: |config: &mut Config, value: FieldValue| config.proxy_image = unwrap_bool(value),
    },
    FieldSpec {
        name: "proxy_image_only",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.proxy_image_only),
        write: |config: &mut Config, value: FieldValue| {
            config.proxy_image_only = unwrap_bool(value)
        },
    },
    FieldSpec {
        name: "rpc_interface",
        kind: FieldKind::Text,
        optional: false,
        read: |config: &Config| FieldValue::Text(config.rpc_interface.clone()),
        write: |config: &mut Config, value: FieldValue| config.rpc_interface = unwrap_text(value),
    },
    FieldSpec {
        name: "rpc_port",
        kind: FieldKind::Int,
        optional: true,
        read: |config: &Config| match config.rpc_port {
            Some(value) => FieldValue::Int(value),
            None => FieldValue::Unset,
        },
        write: |config: &mut Config, value: FieldValue| {
            config.rpc_port = unwrap_optional_int(value)
        },
    },
    FieldSpec {
        name: "rpc_secret",
        kind: FieldKind::Text,
        optional: true,
        read: |config: &Config| match &config.rpc_secret {
            Some(value) => FieldValue::Text(value.clone()),
            None => FieldValue::Unset,
        },
        write: |config: &mut Config, value: FieldValue| {
            config.rpc_secret = unwrap_optional_text(value)
        },
    },
    FieldSpec {
        name: "rpc_open_browser",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.rpc_open_browser),
        write: |config: &mut Config, value: FieldValue| {
            config.rpc_open_browser = unwrap_bool(value)
        },
    },
    FieldSpec {
        name: "make_archive",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.make_archive),
        write: |config: &mut Config, value: FieldValue| config.make_archive = unwrap_bool(value),
    },
    FieldSpec {
        name: "download_range",
        kind: FieldKind::RangeList,
        optional: true,
        read: |config: &Config| match &config.download_range {
            Some(rows) => FieldValue::RangeList(rows.clone()),
            None => FieldValue::Unset,
        },
        write: |config: &mut Config, value: FieldValue| {
            config.download_range = unwrap_optional_range_list(value)
        },
    },
    FieldSpec {
        name: "scan_thread_cnt",
        kind: FieldKind::Int,
        optional: false,
        read: |config: &Config| FieldValue::Int(config.scan_thread_cnt),
        write: |config: &mut Config, value: FieldValue| config.scan_thread_cnt = unwrap_int(value),
    },
    FieldSpec {
        name: "download_thread_cnt",
        kind: FieldKind::Int,
        optional: false,
        read: |config: &Config| FieldValue::Int(config.download_thread_cnt),
        write: |config: &mut Config, value: FieldValue| {
            config.download_thread_cnt = unwrap_int(value)
        },
    },
    FieldSpec {
        name: "download_timeout",
        kind: FieldKind::Int,
        optional: false,
        read: |config: &Config| FieldValue::Int(config.download_timeout),
        write: |config: &mut Config, value: FieldValue| config.download_timeout = unwrap_int(value),
    },
    FieldSpec {
        name: "ignored_errors",
        kind: FieldKind::IntList,
        optional: false,
        read: |config: &Config| FieldValue::IntList(config.ignored_errors.clone()),
        write: |config: &mut Config, value: FieldValue| {
            config.ignored_errors = unwrap_int_list(value)
        },
    },
    FieldSpec {
        name: "log_path",
        kind: FieldKind::Text,
        optional: false,
        read: |config: &Config| FieldValue::Text(config.log_path.clone()),
        write: |config: &mut Config, value: FieldValue| config.log_path = unwrap_text(value),
    },
    FieldSpec {
        name: "log_verbose",
        kind: FieldKind::Int,
        optional: false,
        read: |config: &Config| FieldValue::Int(config.log_verbose),
        write: |config: &mut Config, value: FieldValue| config.log_verbose = unwrap_int(value),
    },
    FieldSpec {
        name: "save_tasks",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.save_tasks),
        write: |config: &mut Config, value: FieldValue| config.save_tasks = unwrap_bool(value),
    },
    FieldSpec {
        name: "delete_task_files",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.delete_task_files),
        write: |config: &mut Config, value: FieldValue| {
            config.delete_task_files = unwrap_bool(value)
        },
    },
    FieldSpec {
        name: "low_speed_threshold",
        kind: FieldKind::Int,
        optional: false,
        read: |config: &Config| FieldValue::Int(config.low_speed_threshold),
        write: |config: &mut Config, value: FieldValue| {
            config.low_speed_threshold = unwrap_int(value)
        },
    },
    FieldSpec {
        name: "auto_update",
        kind: FieldKind::Text,
        optional: false,
        read: |config: &Config| FieldValue::Text(config.auto_update.clone()),
        write: |config: &mut Config, value: FieldValue| config.auto_update = unwrap_text(value),
    },
    FieldSpec {
        name: "update_beta_channel",
        kind: FieldKind::Bool,
        optional: false,
        read: |config: &Config| FieldValue::Bool(config.update_beta_channel),
        write: |config: &mut Config, value: FieldValue| {
            config.update_beta_channel = unwrap_bool(value)
        },
    },
];

fn field_spec(name: &str) -> Option<&'static FieldSpec> {
    FIELD_SPECS.iter().find(|spec| spec.name == name)
}

/// The plain type a configuration file may use for one field.
///
/// Optional fields are declared with their payload type: a file writes the
/// value it wants and omits the key to leave it unset, so `Some(...)` never has
/// to appear in a configuration file.
fn host_type(kind: FieldKind) -> HostTypeSchema {
    match kind {
        FieldKind::Bool => HostTypeSchema::Bool,
        FieldKind::Int => HostTypeSchema::Int,
        FieldKind::Text => HostTypeSchema::String,
        FieldKind::TextList => HostTypeSchema::Array(Box::new(HostTypeSchema::String)),
        FieldKind::IntList => HostTypeSchema::Array(Box::new(HostTypeSchema::Int)),
        FieldKind::RangeList => HostTypeSchema::Array(Box::new(HostTypeSchema::Array(Box::new(
            HostTypeSchema::Int,
        )))),
    }
}

/// The only host catalog configuration modules are compiled against.
///
/// A configuration module is a pure data export: it imports no host module and
/// calls no host function, so the catalog advertises no functions. It does
/// carry the `Config` struct so a module can annotate against the shape the
/// application owns instead of redeclaring it.
fn config_catalog() -> Arc<HostApiCatalog> {
    static CATALOG: OnceLock<Arc<HostApiCatalog>> = OnceLock::new();
    Arc::clone(CATALOG.get_or_init(|| {
        let mut builder = HostApiBuilder::new();
        let fields = FIELD_SPECS
            .iter()
            .map(|spec| HostStructField::new(spec.name, host_type(spec.kind)))
            .collect();
        builder.named_struct(HostStructSchema::new(CONFIG_STRUCT, fields));
        Arc::new(builder.build().expect("configuration catalog"))
    }))
}

/// The catalog for a module that declares its own `Config` struct.
///
/// Installing the host struct would make that declaration a duplicate schema
/// error, so a self-declaring module keeps the empty catalog it was written
/// against.
fn legacy_catalog() -> Arc<HostApiCatalog> {
    static CATALOG: OnceLock<Arc<HostApiCatalog>> = OnceLock::new();
    Arc::clone(CATALOG.get_or_init(|| Arc::new(HostApiCatalog::default())))
}

/// The only host registries configuration modules are bound to.
///
/// [`HostFunctionRegistry::restricted`] keeps the standard surface registered
/// but grants neither builtin nor host-import capabilities; binding through
/// [`HostFunctionRegistry::bind_vm_cached`] also disables the VM's default host
/// fallback and installs that empty grant list. A configuration module can
/// therefore neither spawn a process, touch the filesystem, open a network
/// surface nor run any other host builtin.
fn config_registry() -> &'static HostFunctionRegistry {
    static REGISTRY: OnceLock<HostFunctionRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = HostFunctionRegistry::restricted();
        registry
            .install_named_struct_schemas(catalog_named_struct_schemas(config_catalog().as_ref()))
            .expect("configuration struct bodies");
        registry
    })
}

fn legacy_registry() -> &'static HostFunctionRegistry {
    static REGISTRY: OnceLock<HostFunctionRegistry> = OnceLock::new();
    REGISTRY.get_or_init(HostFunctionRegistry::restricted)
}

/// True when the source declares its own `Config` struct.
fn declares_config_struct(source: &str) -> bool {
    static DECL: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^[ 	]*struct[ 	]+Config[ 	]*\{").expect("struct declaration regex")
    });
    source
        .lines()
        .any(|line| DECL.is_match(line.trim_start_matches(' ')))
}

fn catalog_for(source: &str) -> Arc<HostApiCatalog> {
    if declares_config_struct(source) {
        legacy_catalog()
    } else {
        config_catalog()
    }
}

fn registry_for(source: &str) -> &'static HostFunctionRegistry {
    if declares_config_struct(source) {
        legacy_registry()
    } else {
        config_registry()
    }
}

impl Config {
    /// Load configuration from `root`, applying the reference priority:
    /// existing `config.rss` (only), then `config.py`, then defaults.
    pub fn load(root: &Path) -> Result<Loaded, ConfigError> {
        Self::load_with_source(root, &DiskSource)
    }

    pub fn load_with_source<S: ConfigSource>(
        root: &Path,
        source: &S,
    ) -> Result<Loaded, ConfigError> {
        if !root.is_dir() {
            return Err(ConfigError::RootUnavailable {
                path: root.to_path_buf(),
            });
        }
        let rss = root.join(CONFIG_FILE);
        if source.is_file(&rss) {
            let text = source.read(&rss, None)?;
            let config = Self::decode_rss(&text)?;
            return Ok(Loaded {
                config,
                origin: Origin::Rss,
                path: rss,
            });
        }
        let legacy = root.join(LEGACY_CONFIG_FILE);
        if source.is_file(&legacy) {
            let text = source.read(&legacy, Some(MAX_IMPORT_BYTES))?;
            let imported = import_python(&text)?;
            let (config, created) = imported.create_with(root)?;
            return Ok(Loaded {
                config,
                origin: if created {
                    Origin::ImportedPython
                } else {
                    Origin::Rss
                },
                path: rss,
            });
        }
        let (config, created) = Self::default().create_with(root)?;
        Ok(Loaded {
            config,
            origin: if created {
                Origin::Defaults
            } else {
                Origin::Rss
            },
            path: rss,
        })
    }

    /// Write `config.rss` atomically. Never touches `config.py`.
    #[allow(dead_code)] // explicit save lands with the RPC/CLI config actions
    pub fn save(&self, root: &Path) -> Result<(), ConfigError> {
        if !root.is_dir() {
            return Err(ConfigError::RootUnavailable {
                path: root.to_path_buf(),
            });
        }
        let source = self.encode_rss()?;
        // Refuse to publish a module the pinned SDK cannot decode.
        Self::decode_rss(&source)?;
        let target = root.join(CONFIG_FILE);
        let stage = write_stage(root, &source)?;
        if let Err(error) = fs::rename(&stage, &target) {
            let _ = fs::remove_file(&stage);
            return Err(ConfigError::io(&target, error));
        }
        Ok(())
    }

    /// Atomically create `config.rss` if it does not exist.
    ///
    /// If another complete, valid `config.rss` appeared concurrently, that
    /// file wins and is returned unchanged.
    #[allow(dead_code)] // first-migration path uses `create_with` directly
    pub fn create_if_absent(&self, root: &Path) -> Result<Config, ConfigError> {
        self.create_with(root).map(|(config, _)| config)
    }

    fn create_with(&self, root: &Path) -> Result<(Config, bool), ConfigError> {
        if !root.is_dir() {
            return Err(ConfigError::RootUnavailable {
                path: root.to_path_buf(),
            });
        }
        let source = self.encode_rss()?;
        Self::decode_rss(&source)?;
        let target = root.join(CONFIG_FILE);
        let stage = write_stage(root, &source)?;
        match fs::hard_link(&stage, &target) {
            Ok(()) => {
                let _ = fs::remove_file(&stage);
                Ok((self.clone(), true))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let _ = fs::remove_file(&stage);
                let text = read_text(&target, None)?;
                let config = Self::decode_rss(&text)?;
                Ok((config, false))
            }
            Err(error) => {
                let _ = fs::remove_file(&stage);
                Err(ConfigError::io(&target, error))
            }
        }
    }

    /// Encode this configuration as a configuration module.
    ///
    /// The module is a plain map literal: the schema lives in [`FIELD_SPECS`],
    /// so a file carries values only. Unset optional fields are omitted, which
    /// is exactly what a hand-written file expresses by leaving the key out.
    pub fn encode_rss(&self) -> Result<String, ConfigError> {
        validate(self)?;
        let mut out = String::new();
        out.push_str(
            "// Generated by xeHentai. config.rss is the configuration source of truth.\n",
        );
        out.push_str(
            "// Keep only the keys you want to change; a missing key uses the built-in default.\n",
        );
        out.push_str("// The legacy config.py is imported once; edit this file afterwards.\n\n{\n");
        for spec in &FIELD_SPECS {
            let value = (spec.read)(self);
            if value == FieldValue::Unset {
                continue;
            }
            out.push_str(&format!(
                "    {}: {},\n",
                spec.name,
                render_value(spec.kind, &value)?
            ));
        }
        out.push_str("};\n");
        Ok(out)
    }

    /// Compile and execute a configuration module through the pinned SDK.
    ///
    /// Compilation and binding use one minimal, explicitly restricted host
    /// surface. Binding happens before execution, so an ungranted capability is
    /// denied without any process, filesystem or network side effect, and the
    /// default host fallback is never installed.
    pub fn decode_rss(source: &str) -> Result<Config, ConfigError> {
        let options = CompileSourceFileOptions::new().with_host_api_catalog(catalog_for(source));
        let compiled =
            compile_source_with_flavor_and_options(source, SourceFlavor::RustScript, options)
                .map_err(|error| ConfigError::RssCompile(error.to_string()))?;
        let mut vm = crate::guest_boundary::open_vm(compiled.program);
        registry_for(source)
            .bind_vm_cached(&mut vm)
            .map_err(|error| ConfigError::RssDenied(error.to_string()))?;
        let status = vm
            .run()
            .map_err(|error| ConfigError::RssRuntime(error.to_string()))?;
        if status != VmStatus::Halted {
            return Err(ConfigError::RssRuntime(format!(
                "configuration module ended with {status:?}"
            )));
        }
        let value = vm
            .stack()
            .last()
            .cloned()
            .ok_or_else(|| ConfigError::RssShape("module produced no value".into()))?;
        extract_config(&value)
    }
}

fn validate(config: &Config) -> Result<(), ConfigError> {
    let range = |key: &'static str, value: String| ConfigError::Range { key, value };
    if let Some(port) = config.rpc_port
        && !(0..=65535).contains(&port)
    {
        return Err(range("rpc_port", port.to_string()));
    }
    if config.scan_thread_cnt < 1 {
        return Err(range("scan_thread_cnt", config.scan_thread_cnt.to_string()));
    }
    if config.download_thread_cnt < 1 {
        return Err(range(
            "download_thread_cnt",
            config.download_thread_cnt.to_string(),
        ));
    }
    if config.download_timeout < 1 {
        return Err(range(
            "download_timeout",
            config.download_timeout.to_string(),
        ));
    }
    if config.low_speed_threshold < 0 {
        return Err(range(
            "low_speed_threshold",
            config.low_speed_threshold.to_string(),
        ));
    }
    Ok(())
}

fn rss_string(value: &str) -> Result<String, ConfigError> {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                return Err(ConfigError::InvalidValue {
                    line: 0,
                    key: "string".into(),
                    detail: format!("unsupported control character U+{:04X}", ch as u32),
                });
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
    Ok(out)
}

fn rss_string_array(values: &[String]) -> Result<String, ConfigError> {
    let mut items = Vec::with_capacity(values.len());
    for value in values {
        items.push(rss_string(value)?);
    }
    Ok(format!("[{}]", items.join(", ")))
}

fn write_stage(root: &Path, source: &str) -> Result<PathBuf, ConfigError> {
    let counter = STAGE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let stage = root.join(format!(
        ".{CONFIG_FILE}.stage-{}-{counter}",
        std::process::id()
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&stage)
        .map_err(|error| ConfigError::io(&stage, error))?;
    let result = file
        .write_all(source.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = result {
        let _ = fs::remove_file(&stage);
        return Err(ConfigError::io(&stage, error));
    }
    Ok(stage)
}

fn shape(name: &str, expected: &str, actual: &Value) -> ConfigError {
    ConfigError::RssShape(format!(
        "field '{name}' must be {expected}, found {actual:?}"
    ))
}

/// Render one decoded field as the literal a configuration module accepts.
fn render_value(kind: FieldKind, value: &FieldValue) -> Result<String, ConfigError> {
    Ok(match (kind, value) {
        (FieldKind::Bool, FieldValue::Bool(value)) => value.to_string(),
        (FieldKind::Int, FieldValue::Int(value)) => value.to_string(),
        (FieldKind::Text, FieldValue::Text(value)) => rss_string(value)?,
        (FieldKind::TextList, FieldValue::TextList(values)) => rss_string_array(values)?,
        (FieldKind::IntList, FieldValue::IntList(values)) => format!(
            "[{}]",
            values
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (FieldKind::RangeList, FieldValue::RangeList(rows)) => format!(
            "[{}]",
            rows.iter()
                .map(|row| format!("[{}, {}]", row[0], row[1]))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        (kind, value) => {
            return Err(ConfigError::InvalidValue {
                line: 0,
                key: "config.rss".into(),
                detail: format!("cannot render {value:?} as {kind:?}"),
            });
        }
    })
}

/// Decode one field, accepting both writer forms.
///
/// An optional field accepts the canonical `Some(payload)` carrier a generated
/// file used to carry, but a plain payload is the form a hand-written file
/// uses; absence of the key is what expresses "not set".
fn parse_value(spec: &FieldSpec, value: &Value) -> Result<FieldValue, ConfigError> {
    let mut plain = value;
    if spec.optional {
        match crate::guest_boundary::decode(value) {
            Ok(None) => return Ok(FieldValue::Unset),
            Ok(Some(payload)) => plain = payload,
            Err(_) => {}
        }
    }
    match spec.kind {
        FieldKind::Bool => match plain {
            Value::Bool(value) => Ok(FieldValue::Bool(*value)),
            other => Err(shape(spec.name, "bool", other)),
        },
        FieldKind::Int => match plain {
            Value::Int(value) => Ok(FieldValue::Int(*value)),
            other => Err(shape(spec.name, "int", other)),
        },
        FieldKind::Text => match plain {
            Value::String(value) => Ok(FieldValue::Text((**value).clone())),
            other => Err(shape(spec.name, "string", other)),
        },
        FieldKind::TextList => match plain {
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, item)| match item {
                    Value::String(value) => Ok((**value).clone()),
                    other => Err(ConfigError::RssShape(format!(
                        "field '{name}[{index}]' must be string, found {other:?}",
                        name = spec.name
                    ))),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(FieldValue::TextList),
            other => Err(shape(spec.name, "[string]", other)),
        },
        FieldKind::IntList => match plain {
            Value::Array(items) => items
                .iter()
                .enumerate()
                .map(|(index, item)| match item {
                    Value::Int(value) => Ok(*value),
                    other => Err(ConfigError::RssShape(format!(
                        "field '{name}[{index}]' must be int, found {other:?}",
                        name = spec.name
                    ))),
                })
                .collect::<Result<Vec<_>, _>>()
                .map(FieldValue::IntList),
            other => Err(shape(spec.name, "[int]", other)),
        },
        FieldKind::RangeList => match plain {
            Value::Array(rows) => {
                let mut out = Vec::with_capacity(rows.len());
                for (index, row) in rows.iter().enumerate() {
                    let Value::Array(pair) = row else {
                        return Err(ConfigError::RssShape(format!(
                            "field '{name}[{index}]' must be a pair, found {row:?}",
                            name = spec.name
                        )));
                    };
                    if pair.len() != 2 {
                        return Err(ConfigError::RssShape(format!(
                            "field '{name}[{index}]' must have exactly two elements",
                            name = spec.name
                        )));
                    }
                    let (Value::Int(start), Value::Int(end)) = (&pair[0], &pair[1]) else {
                        return Err(ConfigError::RssShape(format!(
                            "field '{name}[{index}]' must contain two ints",
                            name = spec.name
                        )));
                    };
                    out.push([*start, *end]);
                }
                Ok(FieldValue::RangeList(out))
            }
            other => Err(shape(spec.name, "[[int]]", other)),
        },
    }
}

/// Read the configuration a module produced.
///
/// Every key is checked against [`FIELD_SPECS`]; a key that is absent keeps the
/// built-in default, so a file only carries the values it wants to change.
fn extract_config(value: &Value) -> Result<Config, ConfigError> {
    let Value::Map(map) = value else {
        return Err(ConfigError::RssShape(format!(
            "configuration module must return a Config-shaped map, found {value:?}"
        )));
    };
    let mut config = Config::default();
    for (key, item) in map.iter() {
        let Value::String(name) = key else {
            return Err(ConfigError::RssShape(format!(
                "configuration map has a non-string key {key:?}"
            )));
        };
        let Some(spec) = field_spec(name.as_str()) else {
            return Err(ConfigError::RssShape(format!(
                "configuration map has unknown field '{name}'"
            )));
        };
        let parsed = parse_value(spec, item)?;
        (spec.write)(&mut config, parsed);
    }
    validate(&config)?;
    Ok(config)
}

/// Import the supported subset of a legacy `config.py` over built-in defaults.
pub fn import_python(source: &str) -> Result<Config, ConfigError> {
    if source.len() > MAX_IMPORT_BYTES {
        return Err(ConfigError::TooLarge {
            path: PathBuf::from(LEGACY_CONFIG_FILE),
            limit: MAX_IMPORT_BYTES,
        });
    }
    let mut config = Config::default();
    let mut aliases: Vec<String> = Vec::new();
    for statement in logical_statements(source)? {
        apply_statement(&mut config, &statement, &mut aliases)?;
    }
    validate(&config)?;
    Ok(config)
}

struct Statement {
    text: String,
    line: usize,
}

fn logical_statements(source: &str) -> Result<Vec<Statement>, ConfigError> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut comment = false;
    let mut depth: i32 = 0;
    let mut line = 1usize;
    let mut start_line = 1usize;
    let mut chars = source.chars().peekable();

    while let Some(ch) = chars.next() {
        if comment {
            if ch == '\n' {
                comment = false;
                line += 1;
                if depth == 0 {
                    finish_statement(&mut statements, &mut current, start_line);
                } else {
                    current.push('\n');
                }
            }
            continue;
        }
        if let Some(current_quote) = quote {
            match ch {
                '\n' => {
                    return Err(ConfigError::Unterminated {
                        line: start_line,
                        what: "string",
                    });
                }
                '\\' => {
                    let Some(escaped) = chars.next() else {
                        return Err(ConfigError::Unterminated {
                            line: start_line,
                            what: "string",
                        });
                    };
                    current.push(ch);
                    if escaped == '\n' {
                        return Err(ConfigError::Unterminated {
                            line: start_line,
                            what: "string",
                        });
                    }
                    current.push(escaped);
                }
                ch if ch == current_quote => {
                    quote = None;
                    current.push(ch);
                }
                ch => current.push(ch),
            }
            continue;
        }
        match ch {
            '\r' => {}
            '\n' => {
                line += 1;
                if depth > 0 {
                    current.push('\n');
                } else {
                    finish_statement(&mut statements, &mut current, start_line);
                }
            }
            '#' => comment = true,
            '"' | '\'' => {
                if current.trim().is_empty() {
                    start_line = line;
                }
                quote = Some(ch);
                current.push(ch);
            }
            '[' => {
                if current.trim().is_empty() {
                    start_line = line;
                }
                depth += 1;
                current.push(ch);
            }
            ']' => {
                depth -= 1;
                if depth < 0 {
                    return Err(ConfigError::InvalidValue {
                        line,
                        key: "<statement>".into(),
                        detail: "unexpected ']'".into(),
                    });
                }
                current.push(ch);
            }
            ch => {
                if current.trim().is_empty() && !ch.is_whitespace() {
                    start_line = line;
                }
                current.push(ch);
            }
        }
    }
    if quote.is_some() {
        return Err(ConfigError::Unterminated {
            line: start_line,
            what: "string",
        });
    }
    if depth != 0 {
        return Err(ConfigError::Unterminated {
            line: start_line,
            what: "array",
        });
    }
    finish_statement(&mut statements, &mut current, start_line);
    Ok(statements)
}

fn finish_statement(statements: &mut Vec<Statement>, current: &mut String, start_line: usize) {
    let text = current.trim().to_string();
    current.clear();
    if !text.is_empty() {
        statements.push(Statement {
            text,
            line: start_line,
        });
    }
}

fn apply_statement(
    config: &mut Config,
    statement: &Statement,
    aliases: &mut Vec<String>,
) -> Result<(), ConfigError> {
    static ASSIGN: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*([\s\S]+)$").expect("assignment regex")
    });
    static CONST_IMPORT: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r"^(?:from\s+xeHentai\s+)?import\s+const(?:\s+as\s+([A-Za-z_][A-Za-z0-9_]*))?$")
            .expect("const import regex")
    });
    let line = statement.line;
    // The reference config.py documents `import const as __c` so error codes can
    // be written by name; honour the statement and remember the alias.
    if let Some(captures) = CONST_IMPORT.captures(&statement.text) {
        let alias = captures.get(1).map_or("const", |alias| alias.as_str());
        if !aliases.iter().any(|bound| bound == alias) {
            aliases.push(alias.to_string());
        }
        return Ok(());
    }
    let Some(captures) = ASSIGN.captures(&statement.text) else {
        return Err(ConfigError::InvalidValue {
            line,
            key: "<statement>".into(),
            detail: "expected a simple 'key = value' assignment".into(),
        });
    };
    let key = captures[1].to_string();
    let raw = captures[2].trim_end();

    match key.as_str() {
        "daemon" => config.daemon = parse_bool(raw, line, &key)?,
        "dir" => config.dir = parse_string(raw, line, &key)?,
        "download_ori" => config.download_ori = parse_bool(raw, line, &key)?,
        "jpn_title" => config.jpn_title = parse_bool(raw, line, &key)?,
        "rename_ori" => config.rename_ori = parse_bool(raw, line, &key)?,
        "proxy" => config.proxy = parse_string_array(raw, line, &key)?,
        "proxy_image" => config.proxy_image = parse_bool(raw, line, &key)?,
        "proxy_image_only" => config.proxy_image_only = parse_bool(raw, line, &key)?,
        "rpc_interface" => config.rpc_interface = parse_string(raw, line, &key)?,
        // The reference file leaves these unset with a literal None, so None is
        // the supported spelling for "not set", not a parse error.
        "rpc_port" => config.rpc_port = parse_optional_int(raw, line, &key, aliases)?,
        "rpc_secret" => config.rpc_secret = parse_optional_string(raw, line, &key)?,
        "rpc_open_browser" => config.rpc_open_browser = parse_bool(raw, line, &key)?,
        "make_archive" => config.make_archive = parse_bool(raw, line, &key)?,
        "download_range" => config.download_range = parse_optional_range(raw, line, &key, aliases)?,
        "scan_thread_cnt" => config.scan_thread_cnt = parse_int(raw, line, &key, aliases)?,
        "download_thread_cnt" => config.download_thread_cnt = parse_int(raw, line, &key, aliases)?,
        "download_timeout" => config.download_timeout = parse_int(raw, line, &key, aliases)?,
        "ignored_errors" => config.ignored_errors = parse_int_array(raw, line, &key, aliases)?,
        "log_path" => config.log_path = parse_string(raw, line, &key)?,
        "log_verbose" => config.log_verbose = parse_int(raw, line, &key, aliases)?,
        "save_tasks" => config.save_tasks = parse_bool(raw, line, &key)?,
        "delete_task_files" => config.delete_task_files = parse_bool(raw, line, &key)?,
        "low_speed_threshold" => config.low_speed_threshold = parse_int(raw, line, &key, aliases)?,
        "auto_update" => config.auto_update = parse_string(raw, line, &key)?,
        "update_beta_channel" => config.update_beta_channel = parse_bool(raw, line, &key)?,
        _ => {
            return Err(ConfigError::UnknownKey { line, key });
        }
    }
    Ok(())
}

/// `None` clears an optional field; anything else is parsed as its payload.
fn parse_optional_int(
    raw: &str,
    line: usize,
    key: &str,
    aliases: &[String],
) -> Result<Option<i64>, ConfigError> {
    if raw == "None" {
        return Ok(None);
    }
    parse_int(raw, line, key, aliases).map(Some)
}

fn parse_optional_string(raw: &str, line: usize, key: &str) -> Result<Option<String>, ConfigError> {
    if raw == "None" {
        return Ok(None);
    }
    parse_string(raw, line, key).map(Some)
}

fn parse_optional_range(
    raw: &str,
    line: usize,
    key: &str,
    aliases: &[String],
) -> Result<Option<Vec<[i64; 2]>>, ConfigError> {
    if raw == "None" {
        return Ok(None);
    }
    parse_range(raw, line, key, aliases).map(Some)
}

/// The error constants the reference `config.py` exposes through `const`.
fn const_int(name: &str) -> Option<i64> {
    Some(match name {
        "ERR_NO_ERROR" => crate::r#const::ERR_NO_ERROR,
        "ERR_URL_NOT_RECOGNIZED" => crate::r#const::ERR_URL_NOT_RECOGNIZED,
        "ERR_CANT_DOWNLOAD_EXH" => crate::r#const::ERR_CANT_DOWNLOAD_EXH,
        "ERR_ONLY_VISIBLE_EXH" => crate::r#const::ERR_ONLY_VISIBLE_EXH,
        "ERR_MALFORMED_HATHDL" => crate::r#const::ERR_MALFORMED_HATHDL,
        "ERR_GALLERY_REMOVED" => crate::r#const::ERR_GALLERY_REMOVED,
        "ERR_IMAGE_RESAMPLED" => crate::r#const::ERR_IMAGE_RESAMPLED,
        "ERR_QUOTA_EXCEEDED" => crate::r#const::ERR_QUOTA_EXCEEDED,
        "ERR_KEY_EXPIRED" => crate::r#const::ERR_KEY_EXPIRED,
        "ERR_NO_PAGEURL_FOUND" => crate::r#const::ERR_NO_PAGEURL_FOUND,
        "ERR_CONNECTION_ERROR" => crate::r#const::ERR_CONNECTION_ERROR,
        "ERR_IP_BANNED" => crate::r#const::ERR_IP_BANNED,
        "ERR_HATH_NOT_FOUND" => crate::r#const::ERR_HATH_NOT_FOUND,
        "ERR_IMAGE_BROKEN" => crate::r#const::ERR_IMAGE_BROKEN,
        "ERR_SCAN_REGEX_FAILED" => crate::r#const::ERR_SCAN_REGEX_FAILED,
        "ERR_STREAM_NOT_IMPLEMENTED" => crate::r#const::ERR_STREAM_NOT_IMPLEMENTED,
        "ERR_TASK_NOT_FOUND" => crate::r#const::ERR_TASK_NOT_FOUND,
        "ERR_SAVE_SESSION_FAILED" => crate::r#const::ERR_SAVE_SESSION_FAILED,
        "ERR_TASK_LEVEL_UNDEF" => crate::r#const::ERR_TASK_LEVEL_UNDEF,
        "ERR_DELETE_RUNNING_TASK" => crate::r#const::ERR_DELETE_RUNNING_TASK,
        "ERR_TASK_CANNOT_PAUSE" => crate::r#const::ERR_TASK_CANNOT_PAUSE,
        "ERR_TASK_CANNOT_RESUME" => crate::r#const::ERR_TASK_CANNOT_RESUME,
        "ERR_RPC_UNAUTHORIZED" => crate::r#const::ERR_RPC_UNAUTHORIZED,
        "ERR_CANNOT_CREATE_DIR" => crate::r#const::ERR_CANNOT_CREATE_DIR,
        "ERR_CANNOT_MAKE_ARCHIVE" => crate::r#const::ERR_CANNOT_MAKE_ARCHIVE,
        "ERR_NOT_RANGE_FORMAT" => crate::r#const::ERR_NOT_RANGE_FORMAT,
        "ERR_RPC_PARSE_ERROR" => crate::r#const::ERR_RPC_PARSE_ERROR,
        "ERR_RPC_INVALID_REQUEST" => crate::r#const::ERR_RPC_INVALID_REQUEST,
        "ERR_RPC_METHOD_NOT_FOUND" => crate::r#const::ERR_RPC_METHOD_NOT_FOUND,
        "ERR_RPC_INVALID_PARAMS" => crate::r#const::ERR_RPC_INVALID_PARAMS,
        "ERR_RPC_EXEC_ERROR" => crate::r#const::ERR_RPC_EXEC_ERROR,
        _ => return None,
    })
}

fn parse_bool(raw: &str, line: usize, key: &str) -> Result<bool, ConfigError> {
    match raw {
        "True" | "true" => Ok(true),
        "False" | "false" => Ok(false),
        _ => Err(ConfigError::InvalidValue {
            line,
            key: key.into(),
            detail: "expected True/False or true/false".into(),
        }),
    }
}

fn parse_int(raw: &str, line: usize, key: &str, aliases: &[String]) -> Result<i64, ConfigError> {
    if let Some((alias, name)) = raw.split_once('.')
        && aliases.iter().any(|bound| bound == alias)
    {
        return const_int(name).ok_or_else(|| ConfigError::InvalidValue {
            line,
            key: key.into(),
            detail: format!("unknown const name '{name}'"),
        });
    }
    static INTEGER: std::sync::LazyLock<Regex> =
        std::sync::LazyLock::new(|| Regex::new(r"^[+-]?[0-9]+$").expect("integer regex"));
    if !INTEGER.is_match(raw) {
        return Err(ConfigError::InvalidValue {
            line,
            key: key.into(),
            detail: "expected a decimal integer".into(),
        });
    }
    raw.parse::<i64>()
        .map_err(|error| ConfigError::InvalidValue {
            line,
            key: key.into(),
            detail: format!("integer out of range: {error}"),
        })
}

fn parse_string(raw: &str, line: usize, key: &str) -> Result<String, ConfigError> {
    let invalid = |detail: &str| ConfigError::InvalidValue {
        line,
        key: key.into(),
        detail: detail.into(),
    };
    let mut chars = raw.chars();
    let Some(quote @ ('"' | '\'')) = chars.next() else {
        return Err(invalid("expected a quoted string"));
    };
    let mut out = String::new();
    loop {
        let Some(ch) = chars.next() else {
            return Err(invalid("unterminated string"));
        };
        if ch == quote {
            if chars.next().is_some() {
                return Err(invalid("trailing content after string"));
            }
            return Ok(out);
        }
        if ch == '\\' {
            let Some(escaped) = chars.next() else {
                return Err(invalid("unterminated escape"));
            };
            match escaped {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                other => {
                    return Err(invalid(&format!("unsupported escape '\\{other}'")));
                }
            }
        } else if ch == '\n' || ch == '\r' {
            return Err(invalid("newline in string literal"));
        } else {
            out.push(ch);
        }
    }
}

fn parse_array<'a>(raw: &'a str, line: usize, key: &str) -> Result<Vec<&'a str>, ConfigError> {
    let invalid = |detail: &str| ConfigError::InvalidValue {
        line,
        key: key.into(),
        detail: detail.into(),
    };
    let trimmed = raw.trim();
    let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    else {
        return Err(invalid("expected an array"));
    };
    let inner = inner.trim();
    if inner.is_empty() {
        return Ok(Vec::new());
    }
    let mut items = Vec::new();
    let mut start = 0usize;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut saw_comma = false;
    for (index, ch) in inner.char_indices() {
        if let Some(current) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == current {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth < 0 {
                    return Err(invalid("unbalanced array"));
                }
            }
            ',' if depth == 0 => {
                items.push(inner[start..index].trim());
                start = index + 1;
                saw_comma = true;
            }
            _ => {}
        }
    }
    if quote.is_some() || depth != 0 {
        return Err(invalid("unbalanced array"));
    }
    let tail = inner[start..].trim();
    if tail.is_empty() {
        if !saw_comma {
            return Err(invalid("empty array element"));
        }
    } else {
        items.push(tail);
    }
    if items.iter().any(|item| item.is_empty()) {
        return Err(invalid("empty array element"));
    }
    Ok(items)
}

fn parse_string_array(raw: &str, line: usize, key: &str) -> Result<Vec<String>, ConfigError> {
    let items = parse_array(raw, line, key)?;
    items
        .into_iter()
        .map(|item| parse_string(item, line, key))
        .collect()
}

fn parse_int_array(
    raw: &str,
    line: usize,
    key: &str,
    aliases: &[String],
) -> Result<Vec<i64>, ConfigError> {
    let items = parse_array(raw, line, key)?;
    items
        .into_iter()
        .map(|item| parse_int(item, line, key, aliases))
        .collect()
}

fn parse_range(
    raw: &str,
    line: usize,
    key: &str,
    aliases: &[String],
) -> Result<Vec<[i64; 2]>, ConfigError> {
    let rows = parse_array(raw, line, key)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let pair = parse_array(row, line, key)?;
        if pair.len() != 2 {
            return Err(ConfigError::InvalidValue {
                line,
                key: key.into(),
                detail: "download_range rows must be [start, end] pairs".into(),
            });
        }
        out.push([
            parse_int(pair[0], line, key, aliases)?,
            parse_int(pair[1], line, key, aliases)?,
        ]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Barrier};

    struct Recording<'a> {
        inner: DiskSource,
        opened: RefCell<Vec<PathBuf>>,
        marker: std::marker::PhantomData<&'a ()>,
    }

    impl<'a> Recording<'a> {
        fn new() -> Self {
            Self {
                inner: DiskSource,
                opened: RefCell::new(Vec::new()),
                marker: std::marker::PhantomData,
            }
        }
    }

    impl ConfigSource for Recording<'_> {
        fn is_file(&self, path: &Path) -> bool {
            self.inner.is_file(path)
        }

        fn read(&self, path: &Path, limit: Option<usize>) -> Result<String, ConfigError> {
            self.opened.borrow_mut().push(path.to_path_buf());
            self.inner.read(path, limit)
        }
    }

    fn root() -> tempfile::TempDir {
        tempfile::tempdir().expect("temp root")
    }

    fn value_map(config: &Config) -> BTreeMap<&'static str, String> {
        let mut map = BTreeMap::new();
        map.insert("daemon", config.daemon.to_string());
        map.insert("dir", config.dir.clone());
        map.insert("download_ori", config.download_ori.to_string());
        map.insert("jpn_title", config.jpn_title.to_string());
        map.insert("rename_ori", config.rename_ori.to_string());
        map.insert("proxy", format!("{:?}", config.proxy));
        map.insert("proxy_image", config.proxy_image.to_string());
        map.insert("proxy_image_only", config.proxy_image_only.to_string());
        map.insert("rpc_interface", config.rpc_interface.clone());
        map.insert("rpc_port", format!("{:?}", config.rpc_port));
        map.insert("rpc_secret", format!("{:?}", config.rpc_secret));
        map.insert("rpc_open_browser", config.rpc_open_browser.to_string());
        map.insert("make_archive", config.make_archive.to_string());
        map.insert("download_range", format!("{:?}", config.download_range));
        map.insert("scan_thread_cnt", config.scan_thread_cnt.to_string());
        map.insert(
            "download_thread_cnt",
            config.download_thread_cnt.to_string(),
        );
        map.insert("download_timeout", config.download_timeout.to_string());
        map.insert("ignored_errors", format!("{:?}", config.ignored_errors));
        map.insert("log_path", config.log_path.clone());
        map.insert("log_verbose", config.log_verbose.to_string());
        map.insert("save_tasks", config.save_tasks.to_string());
        map.insert("delete_task_files", config.delete_task_files.to_string());
        map.insert(
            "low_speed_threshold",
            config.low_speed_threshold.to_string(),
        );
        map.insert("auto_update", config.auto_update.clone());
        map.insert(
            "update_beta_channel",
            config.update_beta_channel.to_string(),
        );
        map
    }

    #[test]
    fn defaults_match_the_reference_configuration() {
        let config = Config::default();
        let expected: BTreeMap<&str, &str> = [
            ("daemon", "false"),
            ("dir", "."),
            ("download_ori", "false"),
            ("jpn_title", "true"),
            ("rename_ori", "false"),
            ("proxy", "[]"),
            ("proxy_image", "true"),
            ("proxy_image_only", "false"),
            ("rpc_interface", "localhost"),
            ("rpc_port", "None"),
            ("rpc_secret", "None"),
            ("rpc_open_browser", "true"),
            ("make_archive", "false"),
            ("download_range", "None"),
            ("scan_thread_cnt", "1"),
            ("download_thread_cnt", "5"),
            ("download_timeout", "10"),
            ("ignored_errors", "[]"),
            ("log_path", "eh.log"),
            ("log_verbose", "2"),
            ("save_tasks", "false"),
            ("delete_task_files", "false"),
            ("low_speed_threshold", "10"),
            ("auto_update", "download"),
            ("update_beta_channel", "false"),
        ]
        .into_iter()
        .collect();
        let actual = value_map(&config);
        assert_eq!(actual.len(), 25);
        let actual: BTreeMap<&str, &str> = actual
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn python_import_overrides_only_named_fields() {
        let source = r#"
# a comment
dir = "downloads"
download_thread_cnt = 5
download_ori = False
proxy = ["socks5://127.0.0.1:1080"]
ignored_errors = [1006, 1004]
download_range = [[1, 5], [8, 8]]
rpc_interface = '127.0.0.1'
rpc_port = 8080
rpc_secret = "se\"cret"
# rpc_port is not set here when commented
log_verbose = 3
"#;
        let config = import_python(source).expect("import");
        assert_eq!(config.dir, "downloads");
        assert_eq!(config.download_thread_cnt, 5);
        assert!(!config.download_ori);
        assert_eq!(config.proxy, vec!["socks5://127.0.0.1:1080"]);
        assert_eq!(config.ignored_errors, vec![1006, 1004]);
        assert_eq!(config.download_range, Some(vec![[1, 5], [8, 8]]));
        assert_eq!(config.rpc_interface, "127.0.0.1");
        assert_eq!(config.rpc_port, Some(8080));
        assert_eq!(config.rpc_secret.as_deref(), Some("se\"cret"));
        assert_eq!(config.log_verbose, 3);
        assert_eq!(config.scan_thread_cnt, 1);
    }

    #[test]
    fn python_import_handles_quotes_comments_crlf_and_multiline_arrays() {
        let source = concat!(
            "# comment with = and [\r\n",
            "dir = \"a#b=c\"  # trailing comment\r\n",
            "log_path = 'C:\\\\temp\\\\eh.log'\r\n",
            "proxy = [\r\n",
            "  \"http://one\",  # first\r\n",
            "  'http://two',\r\n",
            "]\r\n",
            "rpc_secret = \"line1\\nline2\\tend\"\r\n",
            "dir = \"last\"\r\n",
        );
        let config = import_python(source).expect("import");
        assert_eq!(config.dir, "last");
        assert_eq!(config.log_path, "C:\\temp\\eh.log");
        assert_eq!(config.proxy, vec!["http://one", "http://two"]);
        assert_eq!(config.rpc_secret.as_deref(), Some("line1\nline2\tend"));
    }

    #[test]
    fn python_import_allows_empty_values_and_trailing_commas() {
        let source = "proxy = []\nignored_errors = [1, 2,]\nlog_path = \"\"\n";
        let config = import_python(source).expect("import");
        assert!(config.proxy.is_empty());
        assert_eq!(config.ignored_errors, vec![1, 2]);
        assert_eq!(config.log_path, "");
    }

    #[test]
    fn python_import_rejects_everything_outside_the_subset() {
        let cases = [
            ("foo = 1\n", "unknown"),
            ("log_verbose = 1.5\n", "invalid"),
            ("proxy = (\"a\", \"b\")\n", "invalid"),
            ("proxy = {\"a\": 1}\n", "invalid"),
            ("dir = os.getcwd()\n", "invalid"),
            ("scan_thread_cnt = 1 + 2\n", "invalid"),
            ("scan_thread_cnt = 999999999999999999999999\n", "invalid"),
            ("scan_thread_cnt = 1\nnot python\n", "line"),
            ("proxy = [\"a\", 1]\n", "invalid"),
            ("proxy = [\"a\",\n", "unterminated"),
            ("dir = \"unterminated\n", "unterminated"),
            ("scan_thread_cnt = 0\n", "range"),
            ("rpc_port = 70000\n", "range"),
        ];
        for (source, needle) in cases {
            let error = import_python(source).expect_err(source);
            let text = error.to_string();
            assert!(
                text.contains(needle),
                "source {source:?} produced {text:?}, wanted {needle:?}"
            );
        }
    }

    #[test]
    fn rss_reads_are_not_limited_by_the_import_budget() {
        let root = root();
        let mut source = String::new();
        while source.len() <= MAX_IMPORT_BYTES + 16 {
            source.push_str("// padding line for the import budget\n");
        }
        source.push_str(&Config::default().encode_rss().unwrap());
        fs::write(root.path().join(CONFIG_FILE), source).unwrap();
        let loaded = Config::load(root.path()).expect("large config.rss");
        assert_eq!(loaded.config, Config::default());
    }

    #[test]
    fn python_import_enforces_the_input_budget() {
        let source = format!("dir = \"{}\"\n", "x".repeat(MAX_IMPORT_BYTES));
        let error = import_python(&source).expect_err("oversized input");
        assert!(matches!(error, ConfigError::TooLarge { .. }), "{error}");
    }

    #[test]
    fn rss_encoding_round_trips_every_field_without_losing_false_zero_or_empty() {
        let config = Config {
            daemon: true,
            dir: "a\"b\\c\nd\r".into(),
            download_ori: true,
            jpn_title: false,
            rename_ori: false,
            proxy: vec!["http://x:1".into(), "".into()],
            proxy_image: false,
            proxy_image_only: true,
            rpc_interface: "0.0.0.0".into(),
            rpc_port: Some(0),
            rpc_secret: Some("sec\tret".into()),
            rpc_open_browser: false,
            make_archive: true,
            download_range: Some(vec![[1, 1], [3, 7]]),
            scan_thread_cnt: 3,
            download_thread_cnt: 9,
            download_timeout: 60,
            ignored_errors: vec![0, -1, 1006],
            log_path: "".into(),
            log_verbose: 0,
            save_tasks: true,
            delete_task_files: true,
            low_speed_threshold: 0,
            auto_update: "off".into(),
            update_beta_channel: true,
        };
        let source = config.encode_rss().expect("encode");
        assert!(!source.contains("struct Config"), "{source}");
        assert!(!source.contains("Some("), "{source}");
        assert!(!source.contains("config();"), "{source}");
        assert!(source.contains("rpc_port: 0,"), "{source}");
        let decoded = Config::decode_rss(&source).expect("decode");
        assert_eq!(decoded, config);

        let empty = Config::default();
        let decoded = Config::decode_rss(&empty.encode_rss().expect("encode")).expect("decode");
        assert_eq!(decoded, empty);
    }

    #[test]
    fn rss_decoding_reports_compile_runtime_and_shape_errors() {
        let compile_error = Config::decode_rss("fn broken( {").expect_err("compile");
        assert!(
            matches!(compile_error, ConfigError::RssCompile(_)),
            "{compile_error}"
        );

        let runtime_error = Config::decode_rss("1 / 0;").expect_err("runtime");
        assert!(
            matches!(runtime_error, ConfigError::RssRuntime(_)),
            "{runtime_error}"
        );

        let shape_source = "fn main() -> int { 1 }\nmain();\n";
        let shape_error = Config::decode_rss(shape_source).expect_err("shape");
        assert!(
            matches!(shape_error, ConfigError::RssShape(_)),
            "{shape_error}"
        );
    }

    #[test]
    fn load_prefers_rss_and_never_opens_python() {
        let root = root();
        let config = Config {
            dir: "from-rss".into(),
            ..Config::default()
        };
        fs::write(root.path().join(CONFIG_FILE), config.encode_rss().unwrap()).unwrap();
        let legacy = root.path().join(LEGACY_CONFIG_FILE);
        fs::write(&legacy, "dir = \"from-python\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&legacy, fs::Permissions::from_mode(0o000)).unwrap();
        }

        let source = Recording::new();
        let loaded = Config::load_with_source(root.path(), &source).expect("load");
        assert_eq!(loaded.origin, Origin::Rss);
        assert_eq!(loaded.config.dir, "from-rss");
        assert_eq!(
            source.opened.borrow().as_slice(),
            [root.path().join(CONFIG_FILE)]
        );
    }

    #[test]
    fn broken_rss_does_not_fall_back_to_valid_python() {
        let root = root();
        fs::write(root.path().join(CONFIG_FILE), "not a module").unwrap();
        fs::write(root.path().join(LEGACY_CONFIG_FILE), "dir = \"python\"\n").unwrap();
        let source = Recording::new();
        let error = Config::load_with_source(root.path(), &source).expect_err("must fail");
        assert!(matches!(error, ConfigError::RssCompile(_)), "{error}");
        assert_eq!(
            source.opened.borrow().as_slice(),
            [root.path().join(CONFIG_FILE)]
        );
    }

    #[test]
    fn first_import_writes_rss_and_leaves_python_byte_identical() {
        let root = root();
        let python = "dir = \"downloads\"\ndownload_ori = True\nproxy = [\"socks5://x:1\"]\n";
        let legacy = root.path().join(LEGACY_CONFIG_FILE);
        fs::write(&legacy, python).unwrap();

        let loaded = Config::load(root.path()).expect("import");
        assert_eq!(loaded.origin, Origin::ImportedPython);
        assert_eq!(loaded.config.dir, "downloads");
        assert!(loaded.config.download_ori);
        assert_eq!(fs::read(&legacy).unwrap(), python.as_bytes());

        let rss = fs::read_to_string(root.path().join(CONFIG_FILE)).unwrap();
        assert_eq!(Config::decode_rss(&rss).unwrap(), loaded.config);

        fs::write(&legacy, "this is no longer python").unwrap();
        let again = Config::load(root.path()).expect("rss load");
        assert_eq!(again.origin, Origin::Rss);
        assert_eq!(again.config, loaded.config);
    }

    #[test]
    fn missing_configuration_writes_defaults_once() {
        let root = root();
        let first = Config::load(root.path()).expect("defaults");
        assert_eq!(first.origin, Origin::Defaults);
        assert_eq!(first.config, Config::default());
        assert!(root.path().join(CONFIG_FILE).is_file());
        let second = Config::load(root.path()).expect("rss");
        assert_eq!(second.origin, Origin::Rss);
        assert_eq!(second.config, Config::default());
    }

    #[test]
    fn failed_import_leaves_no_partial_rss() {
        let root = root();
        fs::write(root.path().join(LEGACY_CONFIG_FILE), "unknown = 1\n").unwrap();
        let error = Config::load(root.path()).expect_err("import must fail");
        assert!(matches!(error, ConfigError::UnknownKey { .. }), "{error}");
        assert!(!root.path().join(CONFIG_FILE).exists());
    }

    #[test]
    fn save_replaces_only_rss_and_reloads_identically() {
        let root = root();
        let legacy = root.path().join(LEGACY_CONFIG_FILE);
        fs::write(&legacy, "dir = \"python\"\n").unwrap();
        let mut config = Config {
            dir: "saved".into(),
            rpc_port: Some(9999),
            ..Config::default()
        };
        config.save(root.path()).expect("save");
        assert_eq!(fs::read_to_string(&legacy).unwrap(), "dir = \"python\"\n");
        assert_eq!(Config::load(root.path()).expect("load").config, config);

        config.dir = "saved-again".into();
        config.save(root.path()).expect("save again");
        assert_eq!(
            Config::load(root.path()).expect("load").config.dir,
            "saved-again"
        );
        let entries: Vec<_> = fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries.len(), 2, "no stage files remain: {entries:?}");
    }

    #[test]
    fn failed_save_preserves_the_previous_rss() {
        let root = root();
        let config = Config {
            dir: "first".into(),
            ..Config::default()
        };
        config.save(root.path()).expect("save");
        let before = fs::read(root.path().join(CONFIG_FILE)).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o555)).unwrap();
        }
        let mut changed = config.clone();
        changed.dir = "second".into();
        let error = changed.save(root.path()).expect_err("read-only root");
        assert!(matches!(error, ConfigError::Io { .. }), "{error}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(fs::read(root.path().join(CONFIG_FILE)).unwrap(), before);
        assert_eq!(Config::load(root.path()).unwrap().config.dir, "first");
    }

    #[test]
    fn creating_a_new_rss_does_not_clobber_an_existing_valid_one() {
        let root = root();
        let existing = Config {
            dir: "existing".into(),
            ..Config::default()
        };
        existing.save(root.path()).expect("seed");
        let before = fs::read(root.path().join(CONFIG_FILE)).unwrap();

        let candidate = Config {
            dir: "candidate".into(),
            ..Config::default()
        };
        let selected = candidate.create_if_absent(root.path()).expect("create");
        assert_eq!(selected.dir, "existing");
        assert_eq!(fs::read(root.path().join(CONFIG_FILE)).unwrap(), before);
    }

    #[test]
    fn root_must_exist_and_be_a_directory() {
        let missing = tempfile::tempdir().unwrap().path().join("missing");
        let error = Config::load(&missing).expect_err("missing root");
        assert!(
            matches!(error, ConfigError::RootUnavailable { .. }),
            "{error}"
        );
        let file = tempfile::NamedTempFile::new().unwrap();
        let error = Config::load(file.path()).expect_err("file root");
        assert!(
            matches!(error, ConfigError::RootUnavailable { .. }),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn unwritable_root_cannot_create_defaults() {
        use std::os::unix::fs::PermissionsExt;
        let root = root();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let error = Config::load(root.path()).expect_err("unwritable root");
        assert!(matches!(error, ConfigError::Io { .. }), "{error}");
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!root.path().join(CONFIG_FILE).exists());
    }

    #[test]
    fn encoding_rejects_unrepresentable_control_characters() {
        let config = Config {
            log_path: "bad\u{1}path".into(),
            ..Config::default()
        };
        let error = config.encode_rss().expect_err("control character");
        assert!(matches!(error, ConfigError::InvalidValue { .. }), "{error}");
    }

    #[test]
    fn rss_accepts_a_plain_override_map_over_defaults() {
        let source = "{\n    dir: \"/downloads\",\n    download_thread_cnt: 3,\n};\n";
        let config = Config::decode_rss(source).expect("override map");
        let default = Config::default();
        assert_eq!(config.dir, "/downloads");
        assert_eq!(config.download_thread_cnt, 3);
        assert_eq!(config.proxy_image, default.proxy_image);
        assert_eq!(config.rpc_port, None);
    }

    #[test]
    fn rss_accepts_plain_values_for_optional_fields() {
        let source = concat!(
            "{\n",
            "    rpc_port: 8010,\n",
            "    rpc_secret: \"s3cret\",\n",
            "    download_range: [[1, 5], [8, 8]],\n",
            "};\n",
        );
        let config = Config::decode_rss(source).expect("plain optionals");
        assert_eq!(config.rpc_port, Some(8010));
        assert_eq!(config.rpc_secret.as_deref(), Some("s3cret"));
        assert_eq!(config.download_range, Some(vec![[1, 5], [8, 8]]));
    }

    #[test]
    fn rss_keeps_empty_optional_payloads_and_treats_an_empty_map_as_defaults() {
        let config = Config::decode_rss("{ rpc_port: 0, rpc_secret: \"\", download_range: [] };")
            .expect("empty payloads stay set");
        assert_eq!(config.rpc_port, Some(0));
        assert_eq!(config.rpc_secret.as_deref(), Some(""));
        assert_eq!(config.download_range, Some(Vec::new()));
        assert_eq!(
            Config::decode_rss("{};").expect("empty map"),
            Config::default()
        );
    }

    #[test]
    fn rss_legacy_struct_module_with_option_carriers_still_loads() {
        let source = concat!(
            "struct Config {\n",
            "    daemon: bool,\n",
            "    dir: string,\n",
            "    download_ori: bool,\n",
            "    jpn_title: bool,\n",
            "    rename_ori: bool,\n",
            "    proxy: [string],\n",
            "    proxy_image: bool,\n",
            "    proxy_image_only: bool,\n",
            "    rpc_interface: string,\n",
            "    rpc_port: Option<int>,\n",
            "    rpc_secret: Option<string>,\n",
            "    rpc_open_browser: bool,\n",
            "    make_archive: bool,\n",
            "    download_range: Option<[[int]]>,\n",
            "    scan_thread_cnt: int,\n",
            "    download_thread_cnt: int,\n",
            "    download_timeout: int,\n",
            "    ignored_errors: [int],\n",
            "    log_path: string,\n",
            "    log_verbose: int,\n",
            "    save_tasks: bool,\n",
            "    delete_task_files: bool,\n",
            "    low_speed_threshold: int,\n",
            "    auto_update: string,\n",
            "    update_beta_channel: bool,\n",
            "}\n\n",
            "fn config() -> Config {\n",
            "    {\n",
            "        daemon: false,\n",
            "        dir: \"legacy\",\n",
            "        download_ori: false,\n",
            "        jpn_title: true,\n",
            "        rename_ori: false,\n",
            "        proxy: [],\n",
            "        proxy_image: true,\n",
            "        proxy_image_only: false,\n",
            "        rpc_interface: \"localhost\",\n",
            "        rpc_port: Some(8010),\n",
            "        rpc_secret: None,\n",
            "        rpc_open_browser: true,\n",
            "        make_archive: false,\n",
            "        download_range: None,\n",
            "        scan_thread_cnt: 1,\n",
            "        download_thread_cnt: 5,\n",
            "        download_timeout: 10,\n",
            "        ignored_errors: [],\n",
            "        log_path: \"eh.log\",\n",
            "        log_verbose: 2,\n",
            "        save_tasks: false,\n",
            "        delete_task_files: false,\n",
            "        low_speed_threshold: 10,\n",
            "        auto_update: \"download\",\n",
            "        update_beta_channel: false,\n",
            "    }\n",
            "}\n\n",
            "config();\n",
        );
        let config = Config::decode_rss(source).expect("legacy module");
        assert_eq!(config.dir, "legacy");
        assert_eq!(config.rpc_port, Some(8010));
        assert_eq!(config.rpc_secret, None);
    }

    #[test]
    fn rss_typed_annotation_uses_the_host_struct_without_a_declaration() {
        // A typed annotation is optional and, like any RSS struct literal,
        // names every field; the payloads stay plain.
        let config = Config {
            rpc_port: Some(8010),
            rpc_secret: Some("s3cret".into()),
            download_range: Some(vec![[1, 2]]),
            ..Config::default()
        };
        let encoded = config.encode_rss().expect("encode");
        let map = encoded.split_once("\n\n").expect("header").1;
        let map = map.strip_suffix(";\n").expect("map terminator");
        let source = format!(
            "fn config() -> Config {{\n    let current: Config = {map};\n    current\n}}\nconfig();\n"
        );
        let decoded = Config::decode_rss(&source).expect("typed annotation");
        assert_eq!(decoded, config);
    }

    #[test]
    fn rss_rejects_unknown_fields_and_wrong_types() {
        let unknown = Config::decode_rss("{ colour: true };").expect_err("unknown field");
        assert!(unknown.to_string().contains("colour"), "{unknown}");

        let wrong_type = Config::decode_rss("{ rpc_port: \"8010\" };").expect_err("wrong type");
        assert!(wrong_type.to_string().contains("rpc_port"), "{wrong_type}");

        let wrong_list = Config::decode_rss("{ proxy: [1] };").expect_err("wrong element");
        assert!(wrong_list.to_string().contains("proxy[0]"), "{wrong_list}");
    }

    #[test]
    fn python_import_accepts_none_for_optional_keys() {
        let source = "rpc_port = None\nrpc_secret = None\ndownload_range = None\n";
        let config = import_python(source).expect("the reference defaults import");
        assert_eq!(config, Config::default());
    }

    #[test]
    fn python_import_resolves_const_module_error_names() {
        let source = "import const as __c\nignored_errors = [__c.ERR_QUOTA_EXCEEDED, 1004]\n";
        let config = import_python(source).expect("const names");
        assert_eq!(config.ignored_errors, vec![1006, 1004]);

        let unknown = import_python("import const as __c\nignored_errors = [__c.NOPE]\n")
            .expect_err("unknown const name");
        assert!(unknown.to_string().contains("NOPE"), "{unknown}");
    }

    #[test]
    fn generated_rss_is_a_plain_value_map_without_type_declarations() {
        let source = Config::default().encode_rss().expect("encode");
        assert!(source.starts_with("// Generated by xeHentai"), "{source}");
        assert!(source.contains("{\n    daemon: false,"), "{source}");
        assert!(source.ends_with("};\n"), "{source}");
        for spec in &FIELD_SPECS {
            let key = format!("    {}:", spec.name);
            assert_eq!(
                source.contains(&key),
                !spec.optional,
                "field {} presence in {source}",
                spec.name
            );
        }
    }

    #[test]
    fn example_file_is_the_generated_default_module() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let example = fs::read_to_string(root.join("config.example.rss")).expect("example");
        assert_eq!(example, Config::default().encode_rss().expect("encode"));
    }

    /// A structurally valid configuration export with one injected statement.
    ///
    /// The export is byte-for-byte what [`Config::save`] publishes, so a
    /// rejection cannot be explained by a malformed configuration shape.
    fn hostile_rss(import: &str, statement: &str) -> String {
        let encoded = Config {
            dir: "hostile".into(),
            ..Config::default()
        }
        .encode_rss()
        .expect("encode hostile baseline");
        let injected = format!("{statement}\n{encoded}");
        assert!(
            injected.ends_with(&encoded),
            "injection must leave the map last"
        );
        if import.is_empty() {
            injected
        } else {
            format!("{import}\n{injected}")
        }
    }

    /// The refusal must name the capability the module asked for, so a syntax
    /// or shape failure cannot be mistaken for an authority denial.
    fn refused_capability(result: Result<Config, ConfigError>, needle: &str) {
        let error = result.expect_err("hostile configuration must be refused");
        assert!(
            matches!(error, ConfigError::RssDenied(_)),
            "refusal must be an authority denial, got {error}"
        );
        let text = error.to_string();
        assert!(
            text.contains(needle),
            "refusal must name {needle:?}: {text}"
        );
    }

    /// Waits for a worker thread marker; a spawn that happened slightly after
    /// the error still counts as a violated boundary.
    fn marker_shows_up(path: &Path) -> bool {
        for _ in 0..100 {
            if path.exists() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn config_module_cannot_spawn_a_process() {
        let root = root();
        let marker = root.path().join("process-marker");
        let source = hostile_rss(
            "use io;",
            &format!(
                "let child = io::popen(\"printf spawned > '{}'\", \"r\");\nchild;",
                marker.display()
            ),
        );
        let result = Config::decode_rss(&source);
        assert!(
            !marker_shows_up(&marker),
            "configuration module spawned a process"
        );
        refused_capability(result, "io_popen");
    }

    #[test]
    fn config_module_cannot_write_files() {
        let root = root();
        let marker = root.path().join("written-by-config");
        let source = hostile_rss(
            "use io;",
            &format!(
                "let handle = io::open(\"{}\", \"w\");\nhandle;",
                marker.display()
            ),
        );
        let result = Config::decode_rss(&source);
        assert!(
            !marker_shows_up(&marker),
            "configuration module wrote a file"
        );
        refused_capability(result, "io_open");
    }

    #[test]
    fn config_module_cannot_call_standard_host_functions() {
        let source = hostile_rss("", "println(\"config said hello\");");
        let result = Config::decode_rss(&source);
        let error = result.expect_err("standard host functions must be refused");
        assert!(
            matches!(error, ConfigError::RssDenied(_)),
            "refusal must be an authority denial: {error}"
        );
        assert!(error.to_string().contains("print"), "{error}");
    }

    #[test]
    fn config_module_cannot_block_on_host_sleep() {
        let source = hostile_rss("use runtime;", "runtime::sleep(1200);");
        let started = std::time::Instant::now();
        let result = Config::decode_rss(&source);
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(900),
            "configuration executed a blocking host function for {elapsed:?}"
        );
        refused_capability(result, "runtime::sleep");
    }

    #[test]
    fn config_module_cannot_reach_the_network() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("loopback fixture");
        listener.set_nonblocking(true).expect("nonblocking fixture");
        let port = listener.local_addr().expect("fixture address").port();
        let source = hostile_rss(
            "use http;",
            &format!("http::get(\"http://127.0.0.1:{port}/config\");"),
        );
        let error = Config::decode_rss(&source).expect_err("network configuration was accepted");
        assert!(
            matches!(error, ConfigError::RssDenied(_))
                || matches!(error, ConfigError::RssRuntime(_)),
            "{error}"
        );
        assert!(
            error.to_string().contains("http"),
            "refusal must name the network surface: {error}"
        );
        let mut contacts = 0usize;
        for _ in 0..50 {
            match listener.accept() {
                Ok(_) => contacts += 1,
                Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(_) => break,
            }
        }
        assert_eq!(contacts, 0, "configuration opened a loopback connection");
    }

    #[test]
    fn hostile_rss_never_reads_python_and_keeps_the_previous_configuration() {
        let root = root();
        let baseline = Config {
            dir: "baseline".into(),
            ..Config::default()
        };
        baseline.save(root.path()).expect("baseline save");
        let loaded = Config::load(root.path()).expect("baseline load");
        assert_eq!(loaded.config, baseline);

        let marker = root.path().join("loader-process-marker");
        let hostile = hostile_rss(
            "use io;",
            &format!(
                "let child = io::popen(\"printf spawned > '{}'\", \"r\");\nchild;",
                marker.display()
            ),
        );
        fs::write(root.path().join(CONFIG_FILE), &hostile).expect("hostile rss");
        fs::write(root.path().join(LEGACY_CONFIG_FILE), "dir = \"python\"\n").expect("python");
        let before = fs::read(root.path().join(CONFIG_FILE)).expect("hostile bytes");

        let source = Recording::new();
        let error =
            Config::load_with_source(root.path(), &source).expect_err("hostile load must fail");
        assert!(
            matches!(error, ConfigError::RssDenied(_)),
            "loader must refuse the ungranted capability: {error}"
        );
        assert_eq!(
            source.opened.borrow().as_slice(),
            [root.path().join(CONFIG_FILE)],
            "a refused config.rss must never fall back to reading config.py"
        );
        assert_eq!(
            fs::read(root.path().join(CONFIG_FILE)).unwrap(),
            before,
            "a refused load must not rewrite config.rss"
        );
        assert_eq!(
            loaded.config, baseline,
            "a refused load must not replace the previous configuration"
        );
        assert!(!marker_shows_up(&marker), "loader spawned a process");
    }

    #[test]
    fn first_create_revalidates_an_existing_hostile_rss_without_side_effects() {
        let root = root();
        let marker = root.path().join("create-process-marker");
        let hostile = hostile_rss(
            "use io;",
            &format!(
                "let child = io::popen(\"printf spawned > '{}'\", \"r\");\nchild;",
                marker.display()
            ),
        );
        fs::write(root.path().join(CONFIG_FILE), &hostile).expect("hostile rss");
        let before = fs::read(root.path().join(CONFIG_FILE)).expect("hostile bytes");
        let candidate = Config {
            dir: "candidate".into(),
            ..Config::default()
        };
        let error = candidate
            .create_if_absent(root.path())
            .expect_err("an existing hostile rss must fail revalidation");
        assert!(
            matches!(error, ConfigError::RssDenied(_)),
            "revalidation must refuse the ungranted capability: {error}"
        );
        assert_eq!(
            fs::read(root.path().join(CONFIG_FILE)).unwrap(),
            before,
            "revalidation must leave the existing bytes untouched"
        );
        assert!(!marker_shows_up(&marker), "validation spawned a process");
    }

    #[test]
    fn concurrent_first_import_keeps_one_complete_valid_rss() {
        let root = Arc::new(root());
        let barrier = Arc::new(Barrier::new(2));
        let mut handles = Vec::new();
        for dir in ["thread-a", "thread-b"] {
            let root = Arc::clone(&root);
            let barrier = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                let config = Config {
                    dir: dir.into(),
                    ..Config::default()
                };
                barrier.wait();
                config.create_if_absent(root.path()).expect("create")
            }));
        }
        let selected: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let on_disk = Config::load(root.path()).expect("load").config;
        assert!(
            selected.iter().all(|config| config.dir == on_disk.dir),
            "selected {selected:?} but disk has {}",
            on_disk.dir
        );
        assert!(["thread-a", "thread-b"].contains(&on_disk.dir.as_str()));
        assert_eq!(
            fs::read_dir(root.path()).unwrap().count(),
            1,
            "only config.rss exists"
        );
    }
}
