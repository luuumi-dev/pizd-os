use std::env;
use std::fs;
use std::path::Path;
use std::collections::HashSet;
use std::io::Write;
use std::process::{self, Command};

const BOOT_CONFIG_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SystemConfig {
    schema_version: u32,
    platform_arch: String,
    platform_target: String,
    kernel_hostname: String,
    kernel_tick_hz: u32,
    kernel_nx_enforce: bool,
    kernel_log_timestamps: bool,
    console_vga_fg: u8,
    console_vga_bg: u8,
    console_serial_baud: u32,
    memory_heap_kb: u32,
    memory_pmm_max_mb: u32,
    boot_timeout_sec: u32,
    desktop_theme_text: u8,
    desktop_theme_background: u8,
    desktop_theme_bar_text: u8,
    desktop_theme_bar_background: u8,
    desktop_theme_accent: u8,
    desktop_clock: bool,
    desktop_startup_terminals: u32,
    desktop_autostart: bool,
    desktop_text_scale: u32,
}

impl Default for SystemConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            platform_arch: "x86_64".into(),
            platform_target: "qemu-x86_64".into(),
            kernel_hostname: "os".into(),
            kernel_tick_hz: 100,
            kernel_nx_enforce: true,
            kernel_log_timestamps: true,
            console_vga_fg: 15,
            console_vga_bg: 0,
            console_serial_baud: 38400,
            memory_heap_kb: 512,
            memory_pmm_max_mb: 128,
            boot_timeout_sec: 3,
            desktop_theme_text: 7,
            desktop_theme_background: 0,
            desktop_theme_bar_text: 0,
            desktop_theme_bar_background: 7,
            desktop_theme_accent: 11,
            desktop_clock: true,
            desktop_startup_terminals: 1,
            desktop_autostart: true,
            desktop_text_scale: 100,
        }
    }
}

#[derive(Debug)]
struct ParseError {
    line: usize,
    msg: String,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "system.toml:{}: {}", self.line, self.msg)
    }
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in line.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match ch {
            '\\' if in_str => esc = true,
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn parse_string(raw: &str, line: usize) -> Result<String, ParseError> {
    let s = raw.trim();
    if !s.starts_with('"') || !s.ends_with('"') || s.len() < 2 {
        return Err(ParseError {
            line,
            msg: format!("expected quoted string, got `{}`", s),
        });
    }
    let body = &s[1..s.len() - 1];
    // shortcut: this frontend supports literal basic strings only; add TOML escapes with a full parser.
    if body.chars().any(|c| c == '"' || c == '\\' || c.is_control()) {
        return Err(ParseError { line, msg: "embedded quotes, escapes and control characters are unsupported".into() });
    }
    Ok(body.to_string())
}

fn parse_u32(raw: &str, line: usize) -> Result<u32, ParseError> {
    raw.trim().parse::<u32>().map_err(|_| ParseError {
        line,
        msg: format!("expected unsigned integer, got `{}`", raw.trim()),
    })
}

/// Атрибут VGA: 0..=15.
fn parse_color(raw: &str, line: usize) -> Result<u8, ParseError> {
    let n = parse_u32(raw, line)?;
    if n > 15 {
        return Err(ParseError {
            line,
            msg: format!("color must be 0..=15, got {}", n),
        });
    }
    Ok(n as u8)
}

fn parse_bool(raw: &str, line: usize) -> Result<bool, ParseError> {
    match raw.trim() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(ParseError {
            line,
            msg: format!("expected boolean (true/false), got `{}`", other),
        }),
    }
}

fn parse_toml(src: &str) -> Result<SystemConfig, ParseError> {
    let mut cfg = SystemConfig::default();
    let mut section = String::new();
    let mut has_schema_version = false;
    let mut seen_keys = HashSet::new();
    let mut seen_sections = HashSet::new();

    for (idx, raw_line) in src.lines().enumerate() {
        let line_no = idx + 1;
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            if !seen_sections.insert(section.clone()) {
                return Err(ParseError { line: line_no, msg: format!("duplicate section `{}`", section) });
            }
            match section.as_str() {
                "platform" | "kernel" | "console" | "memory" | "boot" | "desktop" => {}
                other => {
                    return Err(ParseError {
                        line: line_no,
                        msg: format!("unknown section `[{}]`", other),
                    });
                }
            }
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(ParseError {
                line: line_no,
                msg: format!("expected `key = value`, got `{}`", line),
            });
        };
        let key = k.trim();
        let val = v.trim();
        let full_key = if section.is_empty() {
            key.to_string()
        } else {
            format!("{}.{}", section, key)
        };

        if !seen_keys.insert(full_key.clone()) {
            return Err(ParseError { line: line_no, msg: format!("duplicate key `{}`", full_key) });
        }
        match full_key.as_str() {
            "schema_version" => {
                cfg.schema_version = parse_u32(val, line_no)?;
                has_schema_version = true;
            }
            "platform.arch" => cfg.platform_arch = parse_string(val, line_no)?,
            "platform.target" => cfg.platform_target = parse_string(val, line_no)?,
            "kernel.hostname" => cfg.kernel_hostname = parse_string(val, line_no)?,
            "kernel.tick_hz" => cfg.kernel_tick_hz = parse_u32(val, line_no)?,
            "kernel.nx_enforce" => cfg.kernel_nx_enforce = parse_bool(val, line_no)?,
            "kernel.log_timestamps" => cfg.kernel_log_timestamps = parse_bool(val, line_no)?,
            "console.vga_fg" => {
                let n = parse_u32(val, line_no)?;
                if n > 15 {
                    return Err(ParseError { line: line_no, msg: "console.vga_fg must be 0..=15".into() });
                }
                cfg.console_vga_fg = n as u8;
            }
            "console.vga_bg" => {
                let n = parse_u32(val, line_no)?;
                if n > 15 {
                    return Err(ParseError { line: line_no, msg: "console.vga_bg must be 0..=15".into() });
                }
                cfg.console_vga_bg = n as u8;
            }
            "console.serial_baud" => cfg.console_serial_baud = parse_u32(val, line_no)?,
            "memory.heap_kb" => cfg.memory_heap_kb = parse_u32(val, line_no)?,
            "memory.pmm_max_mb" => cfg.memory_pmm_max_mb = parse_u32(val, line_no)?,
            "boot.timeout_sec" => cfg.boot_timeout_sec = parse_u32(val, line_no)?,
            "desktop.theme_text" => cfg.desktop_theme_text = parse_color(val, line_no)?,
            "desktop.theme_background" => cfg.desktop_theme_background = parse_color(val, line_no)?,
            "desktop.theme_bar_text" => cfg.desktop_theme_bar_text = parse_color(val, line_no)?,
            "desktop.theme_bar_background" => {
                cfg.desktop_theme_bar_background = parse_color(val, line_no)?
            }
            "desktop.theme_accent" => cfg.desktop_theme_accent = parse_color(val, line_no)?,
            "desktop.clock" => cfg.desktop_clock = parse_bool(val, line_no)?,
            "desktop.autostart" => cfg.desktop_autostart = parse_bool(val, line_no)?,
            "desktop.text_scale" => {
                let n = parse_u32(val, line_no)?;
                if !(100..=200).contains(&n) {
                    return Err(ParseError {
                        line: line_no,
                        msg: "desktop.text_scale must be 100..=200".into(),
                    });
                }
                cfg.desktop_text_scale = n;
            }
            "desktop.startup_terminals" => {
                let n = parse_u32(val, line_no)?;
                if n > 4 {
                    return Err(ParseError {
                        line: line_no,
                        msg: "desktop.startup_terminals must be 0..=4".into(),
                    });
                }
                cfg.desktop_startup_terminals = n;
            }
            other => {
                return Err(ParseError {
                    line: line_no,
                    msg: format!("unknown configuration key `{}`", other),
                });
            }
        }
    }

    if !has_schema_version || cfg.schema_version != 1 {
        return Err(ParseError {
            line: 1,
            msg: format!("schema_version must be 1 (got {})", cfg.schema_version),
        });
    }
    if cfg.platform_arch != "x86_64" {
        return Err(ParseError {
            line: 1,
            msg: format!("unsupported platform.arch `{}` (only x86_64 supported)", cfg.platform_arch),
        });
    }
    if cfg.platform_target != "qemu-x86_64" {
        return Err(ParseError { line: 1, msg: "unsupported platform.target (only qemu-x86_64 supported)".into() });
    }
    if !(20..=1000).contains(&cfg.kernel_tick_hz) {
        return Err(ParseError {
            line: 1,
            msg: format!("kernel.tick_hz must be 20..=1000 (got {})", cfg.kernel_tick_hz),
        });
    }
    if cfg.kernel_hostname.is_empty() || cfg.kernel_hostname.len() > 24 || !cfg.kernel_hostname.is_ascii() {
        return Err(ParseError {
            line: 1,
            msg: "kernel.hostname must be 1..=24 ASCII characters".into(),
        });
    }
    if cfg.console_vga_fg == cfg.console_vga_bg {
        return Err(ParseError {
            line: 1,
            msg: "console.vga_fg and console.vga_bg cannot be identical (unreadable console)".into(),
        });
    }
    if !matches!(cfg.console_serial_baud, 9600 | 19200 | 38400 | 57600 | 115200) {
        return Err(ParseError {
            line: 1,
            msg: "console.serial_baud must be one of 9600, 19200, 38400, 57600, 115200".into(),
        });
    }
    if !(64..=4096).contains(&cfg.memory_heap_kb) {
        return Err(ParseError {
            line: 1,
            msg: "memory.heap_kb must be 64..=4096".into(),
        });
    }

    if !(8..=1024).contains(&cfg.memory_pmm_max_mb) {
        return Err(ParseError { line: 1, msg: "memory.pmm_max_mb must be 8..=1024 (identity-map limit)".into() });
    }
    if cfg.boot_timeout_sec != SystemConfig::default().boot_timeout_sec {
        return Err(ParseError { line: 1, msg: "boot.timeout_sec is not implemented: current direct QEMU boot has no boot menu".into() });
    }
    Ok(cfg)
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn canonical_string(c: &SystemConfig) -> String {
    format!(
        "schema_version = {}\n\n[platform]\narch = \"{}\"\ntarget = \"{}\"\n\n[kernel]\nhostname = \"{}\"\ntick_hz = {}\nnx_enforce = {}\nlog_timestamps = {}\n\n[console]\nvga_fg = {}\nvga_bg = {}\nserial_baud = {}\n\n[memory]\nheap_kb = {}\npmm_max_mb = {}\n\n[boot]\ntimeout_sec = {}\n",
        c.schema_version,
        c.platform_arch,
        c.platform_target,
        c.kernel_hostname,
        c.kernel_tick_hz,
        c.kernel_nx_enforce,
        c.kernel_log_timestamps,
        c.console_vga_fg,
        c.console_vga_bg,
        c.console_serial_baud,
        c.memory_heap_kb,
        c.memory_pmm_max_mb,
        c.boot_timeout_sec
    )
}

fn diff_plan(old: Option<&SystemConfig>, new: &SystemConfig) -> Vec<(&'static str, &'static str, String)> {
    let mut changes = Vec::new();
    let Some(o) = old else {
        changes.push(("rebuild+reboot", "*", "initial generation".into()));
        return changes;
    };
    if o.platform_arch != new.platform_arch || o.platform_target != new.platform_target {
        changes.push(("rebuild+reboot", "platform", format!("{} -> {}", o.platform_target, new.platform_target)));
    }
    if o.memory_heap_kb != new.memory_heap_kb || o.memory_pmm_max_mb != new.memory_pmm_max_mb {
        changes.push(("rebuild+reboot", "memory", format!("heap={}K, pmm={}M -> heap={}K, pmm={}M", o.memory_heap_kb, o.memory_pmm_max_mb, new.memory_heap_kb, new.memory_pmm_max_mb)));
    }
    if o.kernel_tick_hz != new.kernel_tick_hz {
        changes.push(("rebuild+reboot", "kernel.tick_hz", format!("{} -> {}", o.kernel_tick_hz, new.kernel_tick_hz)));
    }
    if o.kernel_nx_enforce != new.kernel_nx_enforce {
        changes.push(("rebuild+reboot", "kernel.nx_enforce", format!("{} -> {}", o.kernel_nx_enforce, new.kernel_nx_enforce)));
    }
    if o.kernel_log_timestamps != new.kernel_log_timestamps {
        changes.push(("rebuild+reboot", "kernel.log_timestamps", format!("{} -> {}", o.kernel_log_timestamps, new.kernel_log_timestamps)));
    }
    if o.kernel_hostname != new.kernel_hostname {
        changes.push(("rebuild+reboot", "kernel.hostname", format!("{} -> {}", o.kernel_hostname, new.kernel_hostname)));
    }
    if o.console_vga_fg != new.console_vga_fg || o.console_vga_bg != new.console_vga_bg || o.console_serial_baud != new.console_serial_baud {
        changes.push(("rebuild+reboot", "console", format!("fg={} bg={} baud={} -> fg={} bg={} baud={}", o.console_vga_fg, o.console_vga_bg, o.console_serial_baud, new.console_vga_fg, new.console_vga_bg, new.console_serial_baud)));
    }
    if o.boot_timeout_sec != new.boot_timeout_sec {
        changes.push(("reboot", "boot.timeout_sec", format!("{} -> {}", o.boot_timeout_sec, new.boot_timeout_sec)));
    }
    changes
}

fn generate_boot_artifact(c: &SystemConfig, gen_id: u32, hash: u64, out_path: &Path) -> std::io::Result<()> {
    let content = format!(
        "// AUTO-GENERATED BY sysconf FROM system.toml — DO NOT EDIT MANUALLY\n\
         pub const FORMAT_VERSION: u32 = {fmt_ver};\n\
         pub const GENERATION_ID: u32 = {gen_id};\n\
         pub const CONFIG_HASH: u64 = 0x{hash:016x};\n\
         pub const TICK_HZ: u32 = {tick_hz};\n\
         pub const NX_ENFORCE: bool = {nx};\n\
         pub const LOG_TIMESTAMPS: bool = {ts};\n\
         pub const VGA_FG: u8 = {fg};\n\
         pub const VGA_BG: u8 = {bg};\n\
         pub const SERIAL_BAUD: u32 = {baud};\n\
         pub const HEAP_KB: usize = {heap_kb};\n\
         pub const PMM_MAX_MB: usize = {pmm_mb};\n\
         pub const HOSTNAME: &str = \"{host}\";\n\
         pub const DESKTOP_TEXT: u8 = {d_text};\n\
         pub const DESKTOP_BG: u8 = {d_bg};\n\
         pub const DESKTOP_BAR_TEXT: u8 = {d_bar_text};\n\
         pub const DESKTOP_BAR_BG: u8 = {d_bar_bg};\n\
         pub const DESKTOP_ACCENT: u8 = {d_accent};\n\
         pub const DESKTOP_CLOCK: bool = {d_clock};\n\
         pub const DESKTOP_STARTUP_TERMINALS: u32 = {d_startup};\n         pub const DESKTOP_AUTOSTART: bool = {d_autostart};\n         pub const DESKTOP_TEXT_SCALE: u32 = {d_scale};\n",
        fmt_ver = BOOT_CONFIG_FORMAT_VERSION,
        gen_id = gen_id,
        hash = hash,
        tick_hz = c.kernel_tick_hz,
        nx = c.kernel_nx_enforce,
        ts = c.kernel_log_timestamps,
        fg = c.console_vga_fg,
        bg = c.console_vga_bg,
        baud = c.console_serial_baud,
        heap_kb = c.memory_heap_kb,
        pmm_mb = c.memory_pmm_max_mb,
        host = c.kernel_hostname,
        d_text = c.desktop_theme_text,
        d_bg = c.desktop_theme_background,
        d_bar_text = c.desktop_theme_bar_text,
        d_bar_bg = c.desktop_theme_bar_background,
        d_accent = c.desktop_theme_accent,
        d_clock = c.desktop_clock,
        d_startup = c.desktop_startup_terminals,
        d_autostart = c.desktop_autostart,
        d_scale = c.desktop_text_scale,
    );
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    atomic_write(out_path, content.as_bytes())
}

// A failed write must never leave a truncated config or generation pointer.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = path.with_extension(format!("tmp.{}", process::id()));
    let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&temp); }
    result
}

fn artifact_generation_id(gens_dir: &Path, cfg: &SystemConfig) -> u32 {
    read_current_gen_id(gens_dir)
        .filter(|&id| load_gen_config(gens_dir, id).as_ref() == Some(cfg))
        .unwrap_or(0)
}

fn restore_generation(gens_dir: &Path, id: u32, build: &Path) -> std::io::Result<()> {
    let dir = gens_dir.join(id.to_string());
    // Validate/read every input before changing any live artifact.
    let src = fs::read(dir.join("system.toml"))?;
    let text = std::str::from_utf8(&src).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    parse_toml(text).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e.to_string()))?;
    let elf = fs::read(dir.join("os.elf"))?;
    let generated = fs::read(dir.join("sysconf_gen.rs"))?;
    if !elf.starts_with(b"\x7fELF") {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "generation kernel is not ELF"));
    }
    fs::create_dir_all(build)?;
    atomic_write(&build.join("sysconf_gen.rs"), &generated)?;
    atomic_write(&build.join("os.elf"), &elf)?;
    atomic_write(&gens_dir.join("current"), format!("{}\n", id).as_bytes())
}

fn read_current_gen_id(gens_dir: &Path) -> Option<u32> {
    let cur = gens_dir.join("current");
    let s = fs::read_to_string(cur).ok()?;
    s.trim().parse::<u32>().ok()
}

fn next_gen_id(gens_dir: &Path) -> u32 {
    let mut max_id = 0u32;
    if let Ok(entries) = fs::read_dir(gens_dir) {
        for e in entries.flatten() {
            if let Ok(name) = e.file_name().into_string() {
                if let Ok(id) = name.parse::<u32>() {
                    if id > max_id {
                        max_id = id;
                    }
                }
            }
        }
    }
    max_id.checked_add(1).expect("generation ID space exhausted")
}

fn load_gen_config(gens_dir: &Path, id: u32) -> Option<SystemConfig> {
    let p = gens_dir.join(id.to_string()).join("system.toml");
    let s = fs::read_to_string(p).ok()?;
    parse_toml(&s).ok()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("help");

    let toml_path = Path::new("system.toml");
    let gens_dir = Path::new("generations");
    let gen_rs_path = Path::new("build/sysconf_gen.rs");

    match cmd {
        "check" => {
            let src = fs::read_to_string(toml_path).unwrap_or_else(|e| {
                eprintln!("error reading system.toml: {}", e);
                process::exit(1);
            });
            match parse_toml(&src) {
                Ok(cfg) => {
                    let hash = fnv1a_64(canonical_string(&cfg).as_bytes());
                    println!("OK: schema_version={} hash=0x{:016x}", cfg.schema_version, hash);
                }
                Err(e) => {
                    eprintln!("INVALID: {}", e);
                    process::exit(1);
                }
            }
        }
        "effective" => {
            let src = fs::read_to_string(toml_path).expect("read system.toml");
            let cfg = parse_toml(&src).unwrap_or_else(|e| {
                eprintln!("INVALID: {}", e);
                process::exit(1);
            });
            print!("{}", canonical_string(&cfg));
        }
        "plan" => {
            let src = fs::read_to_string(toml_path).expect("read system.toml");
            let cfg = parse_toml(&src).unwrap_or_else(|e| {
                eprintln!("INVALID: {}", e);
                process::exit(1);
            });
            let cur_id = read_current_gen_id(gens_dir);
            let old = cur_id.and_then(|id| load_gen_config(gens_dir, id));
            let changes = diff_plan(old.as_ref(), &cfg);
            if changes.is_empty() {
                println!("No changes vs active generation ({:?}).", cur_id);
            } else {
                println!("Plan (destructive actions: none):");
                for (stage, key, detail) in changes {
                    println!("  [{}] {}: {}", stage, key, detail);
                }
            }
        }
        "gen-artifact" => {
            let src = fs::read_to_string(toml_path).expect("read system.toml");
            let cfg = parse_toml(&src).unwrap_or_else(|e| {
                eprintln!("INVALID: {}", e);
                process::exit(1);
            });
            let cur_id = artifact_generation_id(gens_dir, &cfg);
            let hash = fnv1a_64(canonical_string(&cfg).as_bytes());
            generate_boot_artifact(&cfg, cur_id, hash, gen_rs_path).expect("write build/sysconf_gen.rs");
            println!("Generated {} (gen={} hash=0x{:016x})", gen_rs_path.display(), cur_id, hash);
        }
        "apply" => {
            let src = fs::read_to_string(toml_path).expect("read system.toml");
            let cfg = parse_toml(&src).unwrap_or_else(|e| {
                eprintln!("INVALID: {}", e);
                process::exit(1);
            });
            fs::create_dir_all(gens_dir).expect("mkdir generations");
            let cur_id = read_current_gen_id(gens_dir);
            let old = cur_id.and_then(|id| load_gen_config(gens_dir, id));
            let changes = diff_plan(old.as_ref(), &cfg);
            println!("Applying plan:");
            for (stage, key, detail) in &changes {
                println!("  [{}] {}: {}", stage, key, detail);
            }

            let new_id = next_gen_id(gens_dir);
            let canon = canonical_string(&cfg);
            let hash = fnv1a_64(canon.as_bytes());
            let previous_artifact = fs::read(gen_rs_path).ok();
            generate_boot_artifact(&cfg, new_id, hash, gen_rs_path).expect("write sysconf_gen.rs");

            let status = Command::new("make").arg("kernel-only").status();
            if !status.is_ok_and(|s| s.success()) {
                if let Some(bytes) = previous_artifact {
                    atomic_write(gen_rs_path, &bytes).expect("restore prior generated configuration");
                } else {
                    fs::remove_file(gen_rs_path).expect("remove failed generation artifact");
                }
                eprintln!("Build failed; active generation unchanged.");
                process::exit(1);
            }

            let gdir = gens_dir.join(new_id.to_string());
            fs::create_dir(&gdir).expect("reserve new generation directory");
            fs::write(gdir.join("system.toml"), &src).expect("save system.toml");
            fs::write(gdir.join("hash"), format!("0x{:016x}\n", hash)).expect("save hash");
            fs::copy("build/os.elf", gdir.join("os.elf")).expect("copy os.elf");
            fs::copy(gen_rs_path, gdir.join("sysconf_gen.rs")).expect("copy sysconf_gen.rs");

            // Atomic pointer switch via temp file + rename
            atomic_write(&gens_dir.join("current"), format!("{}\n", new_id).as_bytes()).expect("switch current");
            println!("Applied generation {} (hash=0x{:016x}). Reboot QEMU to run.", new_id, hash);
        }
        "status" => {
            let cur_id = read_current_gen_id(gens_dir);
            println!("Active generation: {:?}", cur_id);
            if let Some(id) = cur_id {
                let h = fs::read_to_string(gens_dir.join(id.to_string()).join("hash")).unwrap_or_default();
                println!("Applied hash: {}", h.trim());
            }
            if let Ok(src) = fs::read_to_string(toml_path) {
                if let Ok(cfg) = parse_toml(&src) {
                    let old = cur_id.and_then(|id| load_gen_config(gens_dir, id));
                    let changes = diff_plan(old.as_ref(), &cfg);
                    println!("Pending changes in system.toml: {}", changes.len());
                }
            }
        }
        "history" => {
            let cur_id = read_current_gen_id(gens_dir);
            let mut ids: Vec<u32> = Vec::new();
            if let Ok(entries) = fs::read_dir(gens_dir) {
                for e in entries.flatten() {
                    if let Ok(name) = e.file_name().into_string() {
                        if let Ok(id) = name.parse::<u32>() {
                            ids.push(id);
                        }
                    }
                }
            }
            ids.sort();
            for id in ids {
                let mark = if Some(id) == cur_id { "*" } else { " " };
                let h = fs::read_to_string(gens_dir.join(id.to_string()).join("hash")).unwrap_or_default();
                let cfg = load_gen_config(gens_dir, id);
                let summary = cfg
                    .map(|c| format!("host={} tick_hz={} vga=({},{})", c.kernel_hostname, c.kernel_tick_hz, c.console_vga_fg, c.console_vga_bg))
                    .unwrap_or_default();
                println!("{} gen {:>3}  {}  {}", mark, id, h.trim(), summary);
            }
        }
        "rollback" => {
            let target_id: u32 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or_else(|| {
                eprintln!("usage: sysconf rollback <generation_id>");
                process::exit(1);
            });
            restore_generation(gens_dir, target_id, Path::new("build")).unwrap_or_else(|e| {
                eprintln!("rollback failed: {}", e);
                process::exit(1);
            });
            println!("Rolled back generation {} (kernel and generated artifact restored; system.toml unchanged; make will rebuild the desired configuration).", target_id);
        }
        _ => {
            println!("sysconf <check|effective|plan|gen-artifact|apply|status|history|rollback <id>>");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rejects_unknown_key() {
        let src = "schema_version = 1\n[kernel]\nunknown_knob = 42\n";
        let err = parse_toml(src).unwrap_err();
        assert_eq!(err.line, 3);
        assert!(err.msg.contains("unknown configuration key"));
    }

    #[test]
    fn test_rejects_out_of_range_tick_hz() {
        let src = "schema_version = 1\n[kernel]\ntick_hz = 5\n";
        assert!(parse_toml(src).is_err());
    }

    #[test]
    fn test_defaults_and_diff_plan() {
        let a = parse_toml("schema_version = 1\n").unwrap();
        assert_eq!(a.kernel_tick_hz, 100);
        let b = parse_toml("schema_version = 1\n[kernel]\ntick_hz = 250\nhostname = \"argon\"\n").unwrap();
        let diff = diff_plan(Some(&a), &b);
        assert_eq!(diff.len(), 2);
    }
    #[test]
    fn rejects_duplicate_keys_sections_and_unsafe_strings() {
        for src in [
            "schema_version=1\nschema_version=1",
            "schema_version=1\n[kernel]\nhostname=\"a\"\nhostname=\"b\"",
            "schema_version=1\n[kernel]\n[kernel]",
            "schema_version=1\n[kernel]\nhostname=\"a\"b\"",
            "schema_version=1\n[kernel]\nhostname=\"a\\n\"",
        ] { assert!(parse_toml(src).is_err(), "accepted {src}"); }
    }

    #[test]
    fn rejects_unsupported_platform_boot_and_memory_limits() {
        for src in [
            "schema_version=1\n[platform]\ntarget=\"real-pc\"",
            "schema_version=1\n[boot]\ntimeout_sec=10",
            "schema_version=1\n[memory]\npmm_max_mb=0",
            "schema_version=1\n[memory]\npmm_max_mb=1025",
        ] { assert!(parse_toml(src).is_err(), "accepted {src}"); }
    }

    #[test]
    fn rollback_preflights_inputs_and_keeps_desired_config() {
        let root = env::temp_dir().join(format!("sysconf-test-{}", process::id()));
        fs::create_dir(&root).unwrap();
        let gens = root.join("generations");
        let generation = gens.join("1");
        let build = root.join("build");
        fs::create_dir_all(&generation).unwrap();
        fs::create_dir(&build).unwrap();
        let cfg = canonical_string(&SystemConfig::default());
        fs::write(generation.join("system.toml"), &cfg).unwrap();
        fs::write(generation.join("os.elf"), b"\x7fELFtest").unwrap();
        fs::write(build.join("os.elf"), b"old kernel").unwrap();
        fs::write(root.join("system.toml"), b"pending user edits").unwrap();
        assert!(restore_generation(&gens, 1, &build).is_err());
        assert_eq!(fs::read(build.join("os.elf")).unwrap(), b"old kernel");
        fs::write(generation.join("sysconf_gen.rs"), b"generated").unwrap();
        restore_generation(&gens, 1, &build).unwrap();
        assert_eq!(fs::read(build.join("os.elf")).unwrap(), b"\x7fELFtest");
        assert_eq!(fs::read(root.join("system.toml")).unwrap(), b"pending user edits");
        assert_eq!(fs::read_to_string(gens.join("current")).unwrap(), "1\n");
        assert_eq!(artifact_generation_id(&gens, &SystemConfig::default()), 1);
        let mut changed = SystemConfig::default();
        changed.kernel_tick_hz = 250;
        assert_eq!(artifact_generation_id(&gens, &changed), 0);
        fs::remove_dir_all(root).unwrap();
    }

}
