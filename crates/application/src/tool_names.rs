use muse_router_domain::{DomainError, ToolDef};
use std::collections::{HashMap, HashSet};

pub const MAX_TOOL_NAME_LEN: usize = 64;

/// Deterministic short hash (FNV-1a 32-bit) rendered as 8 hex chars.
fn short_hash(s: &str) -> String {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    format!("{h:08x}")
}

/// Upstream name for an original tool name: `_` prefix, truncated to 64
/// chars with an 8-hex hash suffix of the original name when truncated.
pub fn to_upstream(original: &str) -> String {
    let prefixed = format!("_{original}");
    if prefixed.chars().count() <= MAX_TOOL_NAME_LEN {
        return prefixed;
    }
    let suffix = short_hash(original);
    // keep (64 - 1 underscore - 8 hash) chars of original + '_' + hash at end,
    // with the leading '_' prefix: total = 64.
    let keep = MAX_TOOL_NAME_LEN - 1 - suffix.len();
    let head: String = original.chars().take(keep).collect();
    format!("_{head}{suffix}")
}

/// Per-request bidirectional tool-name map. Lookup is map-only (never
/// "strip first underscore"), so `_foo` round-trips exactly.
#[derive(Debug, Clone, Default)]
pub struct ToolNameMap {
    forward: HashMap<String, String>,
    reverse: HashMap<String, String>,
    custom: HashSet<String>,
}

impl ToolNameMap {
    pub fn build<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Self, DomainError> {
        let mut map = ToolNameMap::default();
        for n in names {
            let up = to_upstream(n);
            if let Some(existing) = map.reverse.get(&up) {
                if existing != n {
                    return Err(DomainError::invalid(format!(
                        "tool names '{existing}' and '{n}' collide upstream as '{up}'"
                    )));
                }
                continue;
            }
            map.forward.insert(n.to_string(), up.clone());
            map.reverse.insert(up, n.to_string());
        }
        Ok(map)
    }

    /// Build from tool definitions, remembering which originals were
    /// declared as custom (freeform) tools by the client.
    pub fn build_from_defs(defs: &[ToolDef]) -> Result<Self, DomainError> {
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        let mut map = Self::build(names)?;
        for d in defs {
            if d.custom {
                map.custom.insert(d.name.clone());
            }
        }
        Ok(map)
    }

    pub fn is_custom(&self, original: &str) -> bool {
        self.custom.contains(original)
    }

    pub fn to_upstream(&self, original: &str) -> String {
        self.forward
            .get(original)
            .cloned()
            .unwrap_or_else(|| to_upstream(original))
    }

    pub fn to_original(&self, upstream: &str) -> String {
        self.reverse
            .get(upstream)
            .cloned()
            .unwrap_or_else(|| upstream.to_string())
    }

    pub fn is_empty(&self) -> bool {
        self.forward.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_and_round_trip() {
        let m = ToolNameMap::build(["bash", "_foo", "Bash"]).unwrap();
        assert_eq!(m.to_upstream("bash"), "_bash");
        assert_eq!(m.to_original("_bash"), "bash");
        assert_eq!(m.to_upstream("_foo"), "__foo");
        assert_eq!(m.to_original("__foo"), "_foo");
        assert_eq!(m.to_original(m.to_upstream("Bash").as_str()), "Bash");
    }

    #[test]
    fn long_names_truncated_with_hash_and_recover() {
        let long = "x".repeat(200);
        let up = to_upstream(&long);
        assert_eq!(up.chars().count(), 64);
        assert!(up.ends_with(&short_hash(&long)));
        let m = ToolNameMap::build([long.as_str()]).unwrap();
        assert_eq!(m.to_original(&up), long);
        // Distinct long names sharing a 55-char prefix differ by hash suffix.
        let a = format!("{}aaaa", "y".repeat(100));
        let b = format!("{}bbbb", "y".repeat(100));
        assert_ne!(to_upstream(&a), to_upstream(&b));
    }
}
