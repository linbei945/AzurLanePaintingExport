//! AssetBundles folder helpers: dependency table, painting list + sort order,
//! environment loading, naming helpers shared with the UI / exporter.

use crate::bundle::{analyze, BundleEnv};
use crate::geometry::Analysis;
use crate::typetree::Value;
use anyhow::Result;
use once_cell::sync::OnceCell;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Version suffix tokens of one skin, in the order they are stripped.
pub const SKIN_VARIANT_TOKENS: [&str; 5] = ["_shophx", "_buildhx", "_n_hx", "_hx", "_n"];

fn variant_rank(variant: &str) -> i32 {
    match variant {
        "" => 0,
        "_n" => 1,
        "_hx" => 2,
        "_n_hx" => 3,
        "_buildhx" => 4,
        "_n_buildhx" => 5,
        "_shophx" => 6,
        "_n_shophx" => 7,
        other => 100 + other.len() as i32,
    }
}

/// `2b_n_hx` -> (`2b`, `_n_hx`). Only n / hx / buildhx / shophx count as
/// variants of the same skin; `_2`, `_alter` etc. are distinct skins.
pub fn split_skin_name(name: &str) -> (String, String) {
    let low = name.to_lowercase();
    let mut end = low.len();
    loop {
        let mut matched = false;
        for token in SKIN_VARIANT_TOKENS {
            if end > token.len() && low.is_char_boundary(end) && low[..end].ends_with(token) {
                end -= token.len();
                matched = true;
                break;
            }
        }
        if !matched {
            break;
        }
    }
    (name[..end].to_string(), low[end..].to_string())
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub enum SkinSeg {
    Num(i64),
    Text(String),
}

fn skin_segments(base: &str) -> Vec<SkinSeg> {
    base.to_lowercase()
        .split('_')
        .map(|seg| {
            if !seg.is_empty() && seg.chars().all(|c| c.is_ascii_digit()) {
                SkinSeg::Num(seg.parse::<i64>().unwrap_or(i64::MAX))
            } else {
                SkinSeg::Text(seg.to_string())
            }
        })
        .collect()
}

/// List sort key: versions of the same skin are adjacent, numeric fields are
/// compared numerically (`_2` before `_10`).
pub fn skin_sort_key(name: &str) -> (Vec<SkinSeg>, i32, String, String) {
    let (base, variant) = split_skin_name(name);
    (
        skin_segments(&base),
        variant_rank(&variant),
        base.to_lowercase(),
        name.to_lowercase(),
    )
}

/// True for "和谐版本" skin names (`_hx` / `_n_hx` / `_buildhx` / `_shophx`).
pub fn is_hx_name(name: &str) -> bool {
    let (_, variant) = split_skin_name(name);
    variant != "" && variant != "_n"
}

/// Paintings are listable only as files (not folders) under `painting/`.
pub fn list_paintings_static(root: &Path) -> Vec<String> {
    let folder = root.join("painting");
    let Ok(rd) = fs::read_dir(&folder) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for ent in rd.flatten() {
        let Ok(ft) = ent.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let name = ent.file_name().to_string_lossy().to_string();
        if name.ends_with("_tex") || name.ends_with(".manifest") || name.ends_with(".resS") {
            continue;
        }
        out.push(name);
    }
    out.sort_by(|a, b| skin_sort_key(a).cmp(&skin_sort_key(b)));
    out
}

fn path_join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for seg in rel.split('/') {
        if !seg.is_empty() {
            p.push(seg);
        }
    }
    p
}

/// Loaded AssetBundles root + dependency table (`dependencies` bundle).
pub struct Source {
    pub root: PathBuf,
    pub table: HashMap<String, Vec<String>>,
}

impl Source {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let table = load_dependency_table(&root);
        Self { root, table }
    }

    pub fn bundle_path(&self, name: &str) -> PathBuf {
        path_join_rel(&self.root, name)
    }

    /// Load the main bundle plus every dependency listed for it.
    pub fn load_env(&self, name: &str) -> Result<BundleEnv> {
        let mut env = BundleEnv::new();
        let path = self.bundle_path(name);
        env.load_bundle_file(name, &path)?;
        if let Some(deps) = self.table.get(name) {
            for dep in deps {
                let p = self.bundle_path(dep);
                if p.is_file() {
                    // Dependencies may be missing in incomplete installs.
                    let _ = env.load_bundle_file(dep, &p);
                }
            }
        }
        Ok(env)
    }

    /// Load and analyze one painting bundle (`painting/<name>`).
    pub fn analyze(&self, painting: &str) -> Result<(BundleEnv, Analysis)> {
        let rel = format!("painting/{painting}");
        let env = self.load_env(&rel)?;
        let analysis = analyze(&env, &rel)?;
        Ok((env, analysis))
    }
}

static SOURCE_CACHE: OnceCell<Mutex<HashMap<String, Arc<Source>>>> = OnceCell::new();

/// Process-wide cache of [`Source`] objects keyed by root folder.
pub fn cached_source(root: &Path) -> Arc<Source> {
    let key = root.to_string_lossy().to_string();
    let cache = SOURCE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(s) = cache.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return s;
    }
    let src = Arc::new(Source::new(root));
    if let Ok(mut m) = cache.lock() {
        m.insert(key, src.clone());
    }
    src
}

/// Drop every cached [`Source`] (call after the AssetBundles folder changes).
pub fn clear_source_cache() {
    if let Some(c) = SOURCE_CACHE.get() {
        if let Ok(mut m) = c.lock() {
            m.clear();
        }
    }
}

/// Parse `dependencies`: a MonoBehaviour with parallel `m_Keys` / `m_Values`
/// arrays; each value holds `m_Dependencies` (bundle paths relative to the root).
pub fn load_dependency_table(root: &Path) -> HashMap<String, Vec<String>> {
    let mut table = HashMap::new();
    let path = root.join("dependencies");
    if !path.is_file() {
        return table;
    }
    let mut env = BundleEnv::new();
    if env.load_bundle_file("dependencies", &path).is_err() {
        return table;
    }
    for sf_idx in 0..env.sfs.len() {
        let objects: Vec<(i64, i32)> = env.sfs[sf_idx]
            .sf
            .objects()
            .map(|o| (o.m_PathID, o.m_ClassID.0))
            .collect();
        for (pid, cid) in objects {
            if cid != crate::bundle::CLASS_MONO_BEHAVIOUR {
                continue;
            }
            let Ok(val) = env.read_object(sf_idx, pid) else { continue };
            parse_dependency_value(&val, &mut table);
            if !table.is_empty() {
                return table;
            }
        }
    }
    table
}

fn parse_dependency_value(val: &Value, table: &mut HashMap<String, Vec<String>>) {
    let Some(keys) = val.get("m_Keys").and_then(|v| v.as_array()) else {
        return;
    };
    let Some(values) = val.get("m_Values").and_then(|v| v.as_array()) else {
        return;
    };
    for (k, v) in keys.iter().zip(values.iter()) {
        let Some(key) = k.as_str() else { continue };
        let mut deps = Vec::new();
        if let Some(arr) = v.get("m_Dependencies").and_then(|d| d.as_array()) {
            for d in arr {
                if let Some(s) = d.as_str() {
                    deps.push(s.to_string());
                }
            }
        }
        table.insert(key.to_string(), deps);
    }
}

/// `a/b:c*?"<>|d` -> `a_b_c_d`
pub fn safe_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_underscore = false;
    for ch in name.chars() {
        let bad = matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|');
        if bad {
            if !last_underscore {
                out.push('_');
                last_underscore = true;
            }
        } else {
            out.push(ch);
            last_underscore = false;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skin_split() {
        assert_eq!(split_skin_name("2b_n_hx"), ("2b".into(), "_n_hx".into()));
        assert_eq!(split_skin_name("2b_n"), ("2b".into(), "_n".into()));
        assert_eq!(split_skin_name("dafeng_6_shophx"), ("dafeng_6".into(), "_shophx".into()));
        assert_eq!(split_skin_name("gezi_buildhx"), ("gezi".into(), "_buildhx".into()));
        assert_eq!(split_skin_name("2b_2"), ("2b_2".into(), "".into()));
        assert_eq!(split_skin_name("bisimai_h"), ("bisimai_h".into(), "".into()));
        assert_eq!(split_skin_name("x_alter"), ("x_alter".into(), "".into()));
    }

    #[test]
    fn skin_sort_grouping() {
        let mut names = vec!["2b_hx", "2b_2_n", "2b", "2b_n_hx", "2b_2", "2b_n"];
        names.sort_by(|a, b| skin_sort_key(a).cmp(&skin_sort_key(b)));
        assert_eq!(names, vec!["2b", "2b_n", "2b_hx", "2b_n_hx", "2b_2", "2b_2_n"]);

        let mut names = vec!["abeikelongbi_10", "abeikelongbi_2_dark", "abeikelongbi", "abeikelongbi_2"];
        names.sort_by(|a, b| skin_sort_key(a).cmp(&skin_sort_key(b)));
        assert_eq!(
            names,
            vec!["abeikelongbi", "abeikelongbi_2", "abeikelongbi_2_dark", "abeikelongbi_10"]
        );

        let mut names = vec!["Abc_n", "abc"];
        names.sort_by(|a, b| skin_sort_key(a).cmp(&skin_sort_key(b)));
        assert_eq!(names, vec!["abc", "Abc_n"]);
    }

    #[test]
    fn hx_names() {
        for s in ["2b_hx", "2b_n_hx", "gezi_2_hx", "dafeng_6_shophx", "gezi_buildhx", "xxx_hx_n"] {
            assert!(is_hx_name(s), "{s}");
        }
        for s in ["2b", "2b_n", "gezi_n", "gezi_build", "hx_test"] {
            assert!(!is_hx_name(s), "{s}");
        }
    }

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("a/b:c*?\"<>|d"), "a_b_c_d");
        assert_eq!(safe_name("2B"), "2B");
    }

    #[test]
    fn list_order_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("AssetBundles");
        fs::create_dir_all(root.join("painting")).unwrap();
        for name in ["2b_n_hx", "2b_2", "2b", "2b_hx", "2b_n", "2b_2_n", "2b_tex"] {
            fs::write(root.join("painting").join(name), b"").unwrap();
        }
        let got = list_paintings_static(&root);
        assert_eq!(got, vec!["2b", "2b_n", "2b_hx", "2b_n_hx", "2b_2", "2b_2_n"]);
    }
}
