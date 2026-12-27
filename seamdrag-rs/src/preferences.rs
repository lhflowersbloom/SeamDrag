use crate::log::log_line;
use crate::win::{exe_path, from_wide_nul, to_wide};
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_NAME: &str = "SeamDrag";
const LEGACY_RUN_NAME: &str = "CrossScreenDrag";

#[derive(Debug, Clone)]
pub struct Preferences {
    pub offset_mm: f64,
    pub gap_mm: f64,
    pub animate: bool,
    pub smooth_cursor: bool,
    pub excluded: Vec<String>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            offset_mm: 0.0,
            gap_mm: 0.0,
            animate: true,
            smooth_cursor: true,
            excluded: Vec::new(),
        }
    }
}

pub fn folder() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("CrossScreenDrag")
}

fn settings_file() -> PathBuf {
    folder().join("settings.json")
}

impl Preferences {
    pub fn normalize(names: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for raw in names {
            let trimmed = raw.trim();
            let stripped = if trimmed.len() >= 4 && trimmed[trimmed.len() - 4..].eq_ignore_ascii_case(".exe") {
                &trimmed[..trimmed.len() - 4]
            } else {
                trimmed
            };
            if stripped.is_empty() {
                continue;
            }
            let lower = stripped.to_ascii_lowercase();
            if seen.insert(lower) {
                out.push(stripped.to_string());
            }
        }
        out
    }

    pub fn load() -> Self {
        let path = settings_file();
        let Ok(text) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match parse_json(&text) {
            Some(mut p) => {
                p.offset_mm = p.offset_mm.clamp(-60.0, 60.0);
                p.gap_mm = p.gap_mm.clamp(0.0, 40.0);
                p.excluded = Self::normalize(p.excluded);
                p
            }
            None => {
                log_line("配置读取失败，使用默认值");
                Self::default()
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let dir = folder();
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let path = settings_file();
        let tmp = dir.join("settings.json.tmp");
        let json = self.to_json();
        fs::write(&tmp, json.as_bytes()).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    fn to_json(&self) -> String {
        let mut out = String::from("{\n");
        out.push_str(&format!("  \"OffsetMm\": {},\n", fmt_f64(self.offset_mm)));
        out.push_str(&format!("  \"GapMm\": {},\n", fmt_f64(self.gap_mm)));
        out.push_str(&format!("  \"Animate\": {},\n", self.animate));
        out.push_str(&format!("  \"SmoothCursor\": {},\n", self.smooth_cursor));
        if self.excluded.is_empty() {
            out.push_str("  \"Excluded\": []\n");
        } else {
            out.push_str("  \"Excluded\": [\n");
            for (i, item) in self.excluded.iter().enumerate() {
                let comma = if i + 1 < self.excluded.len() { "," } else { "" };
                out.push_str(&format!("    \"{}\"{}\n", json_escape(item), comma));
            }
            out.push_str("  ]\n");
        }
        out.push('}');
        out
    }
}

fn fmt_f64(v: f64) -> String {
    if v.fract() == 0.0 {
        format!("{:.0}", v)
    } else {
        format!("{v}")
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn parse_json(text: &str) -> Option<Preferences> {
    let mut p = Preferences::default();
    let bytes = text.as_bytes();
    let mut i = 0;

    fn skip_ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }

    fn parse_str(b: &[u8], i: &mut usize) -> Option<String> {
        skip_ws(b, i);
        if *i >= b.len() || b[*i] != b'"' {
            return None;
        }
        *i += 1;
        let mut s = String::new();
        while *i < b.len() {
            let c = b[*i];
            *i += 1;
            if c == b'"' {
                return Some(s);
            }
            if c == b'\\' && *i < b.len() {
                let esc = b[*i];
                *i += 1;
                match esc {
                    b'"' => s.push('"'),
                    b'\\' => s.push('\\'),
                    b'/' => s.push('/'),
                    b'n' => s.push('\n'),
                    b'r' => s.push('\r'),
                    b't' => s.push('\t'),
                    _ => s.push(esc as char),
                }
            } else {
                // Collect UTF-8 slice cleanly
                let start = *i - 1;
                let rem = std::str::from_utf8(&b[start..]).ok()?;
                let ch = rem.chars().next()?;
                s.push(ch);
                *i = start + ch.len_utf8();
            }
        }
        None
    }

    fn parse_num(b: &[u8], i: &mut usize) -> Option<f64> {
        skip_ws(b, i);
        let start = *i;
        while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'0'..=b'9' | b'.' | b'e' | b'E') {
            *i += 1;
        }
        std::str::from_utf8(&b[start..*i]).ok()?.parse().ok()
    }

    fn parse_bool(b: &[u8], i: &mut usize) -> Option<bool> {
        skip_ws(b, i);
        if b[*i..].starts_with(b"true") {
            *i += 4;
            Some(true)
        } else if b[*i..].starts_with(b"false") {
            *i += 5;
            Some(false)
        } else {
            None
        }
    }

    skip_ws(bytes, &mut i);
    if i >= bytes.len() || bytes[i] != b'{' {
        return None;
    }
    i += 1;

    loop {
        skip_ws(bytes, &mut i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            break;
        }
        let key = parse_str(bytes, &mut i)?;
        skip_ws(bytes, &mut i);
        if i >= bytes.len() || bytes[i] != b':' {
            return None;
        }
        i += 1;
        match key.as_str() {
            "OffsetMm" => p.offset_mm = parse_num(bytes, &mut i)?,
            "GapMm" => p.gap_mm = parse_num(bytes, &mut i)?,
            "Animate" => p.animate = parse_bool(bytes, &mut i)?,
            "SmoothCursor" => p.smooth_cursor = parse_bool(bytes, &mut i)?,
            "Excluded" => {
                skip_ws(bytes, &mut i);
                if i >= bytes.len() || bytes[i] != b'[' {
                    return None;
                }
                i += 1;
                let mut list = Vec::new();
                loop {
                    skip_ws(bytes, &mut i);
                    if i >= bytes.len() {
                        return None;
                    }
                    if bytes[i] == b']' {
                        i += 1;
                        break;
                    }
                    list.push(parse_str(bytes, &mut i)?);
                    skip_ws(bytes, &mut i);
                    if i < bytes.len() && bytes[i] == b',' {
                        i += 1;
                    }
                }
                p.excluded = list;
            }
            _ => {
                // Skip unknown primitive/string/array/object simply
                skip_ws(bytes, &mut i);
                let mut depth = 0i32;
                let mut in_str = false;
                while i < bytes.len() {
                    let c = bytes[i];
                    if in_str {
                        if c == b'\\' {
                            i += 2;
                            continue;
                        }
                        if c == b'"' {
                            in_str = false;
                        }
                    } else {
                        match c {
                            b'"' => in_str = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                if depth == 0 {
                                    break;
                                }
                                depth -= 1;
                            }
                            b',' if depth == 0 => break,
                            _ => {}
                        }
                    }
                    i += 1;
                }
            }
        }
        skip_ws(bytes, &mut i);
        if i < bytes.len() && bytes[i] == b',' {
            i += 1;
        }
    }

    Some(p)
}

fn reg_get_string(key: HKEY, name: &str) -> Option<String> {
    let wname = to_wide(name);
    let mut ty: u32 = 0;
    let mut bytes_len: u32 = 0;
    let res = unsafe {
        RegQueryValueExW(key, wname.as_ptr(), std::ptr::null(), &mut ty, std::ptr::null_mut(), &mut bytes_len)
    };
    if res != ERROR_SUCCESS || ty != REG_SZ || bytes_len == 0 {
        return None;
    }
    let mut buf = vec![0u16; (bytes_len as usize + 1) / 2];
    let res = unsafe {
        RegQueryValueExW(
            key,
            wname.as_ptr(),
            std::ptr::null(),
            &mut ty,
            buf.as_mut_ptr() as *mut u8,
            &mut bytes_len,
        )
    };
    if res != ERROR_SUCCESS {
        return None;
    }
    Some(from_wide_nul(&buf))
}

fn reg_set_string(key: HKEY, name: &str, value: &str) -> Result<(), String> {
    let wname = to_wide(name);
    let wval = to_wide(value);
    let res = unsafe {
        RegSetValueExW(
            key,
            wname.as_ptr(),
            0,
            REG_SZ,
            wval.as_ptr() as *const u8,
            (wval.len() * 2) as u32,
        )
    };
    if res == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format!("写入注册表失败 ({res})"))
    }
}

fn reg_delete_value(key: HKEY, name: &str) {
    let wname = to_wide(name);
    unsafe {
        RegDeleteValueW(key, wname.as_ptr());
    }
}

fn expected_startup_cmd() -> String {
    format!("\"{}\" --tray", exe_path().display())
}

pub fn get_startup() -> bool {
    let wkey = to_wide(RUN_KEY);
    let mut hkey: HKEY = std::ptr::null_mut();
    let res = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wkey.as_ptr(), 0, KEY_READ, &mut hkey) };
    if res != ERROR_SUCCESS {
        return false;
    }
    let has = reg_get_string(hkey, RUN_NAME).is_some() || reg_get_string(hkey, LEGACY_RUN_NAME).is_some();
    unsafe { RegCloseKey(hkey) };
    has
}

pub fn set_startup(enabled: bool) -> Result<(), String> {
    let wkey = to_wide(RUN_KEY);
    let mut hkey: HKEY = std::ptr::null_mut();
    let res = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            wkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_WRITE,
            std::ptr::null(),
            &mut hkey,
            std::ptr::null_mut(),
        )
    };
    if res != ERROR_SUCCESS {
        return Err(format!("打开自启动注册表项失败 ({res})"));
    }
    let result = if enabled {
        let r = reg_set_string(hkey, RUN_NAME, &expected_startup_cmd());
        reg_delete_value(hkey, LEGACY_RUN_NAME);
        r
    } else {
        reg_delete_value(hkey, RUN_NAME);
        reg_delete_value(hkey, LEGACY_RUN_NAME);
        Ok(())
    };
    unsafe { RegCloseKey(hkey) };
    result
}

pub fn refresh_startup_path_if_enabled() {
    let wkey = to_wide(RUN_KEY);
    let mut hkey: HKEY = std::ptr::null_mut();
    let res = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, wkey.as_ptr(), 0, KEY_READ | KEY_WRITE, &mut hkey) };
    if res != ERROR_SUCCESS {
        return;
    }
    let cur_new = reg_get_string(hkey, RUN_NAME);
    let cur_legacy = reg_get_string(hkey, LEGACY_RUN_NAME);
    if cur_new.is_some() || cur_legacy.is_some() {
        let expected = expected_startup_cmd();
        if cur_new.as_deref() != Some(expected.as_str()) || cur_legacy.is_some() {
            let _ = reg_set_string(hkey, RUN_NAME, &expected);
            reg_delete_value(hkey, LEGACY_RUN_NAME);
        }
    }
    unsafe { RegCloseKey(hkey) };
}
