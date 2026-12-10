//! The name generator (docs/DST_PLAN.md section 4.4): a small key space
//! (so clients collide) over an adversarial alphabet.
//!
//! Each seed draws a handful of directory and file names from component
//! classes: plain ASCII, URL and shell metacharacters (`+ % ? # & ; = \ : *
//! " < > |` and space), control characters, trailing dots and spaces,
//! multi-byte and combining characters, names differing only by case or by
//! Unicode normalisation, very long components, and names that look like
//! `.` or `..` without being path syntax for the backend. Which classes a
//! backend accepts is a parameter ([`NameRules`]); the memory backend
//! accepts every string except protocol and chaining markers (`://`,
//! `::`), which the Phase 0 memory world covers separately.

use crate::rng::SimRng;

/// Component classes.
const PLAIN: &[&str] = &["a", "b", "c", "d0", "x_y"];
const META: &[&str] = &[
    "sp ace",
    "pl+us",
    "per%25cent",
    "q?m",
    "ha#sh",
    "a&b",
    "se;mi",
    "e=q",
    "back\\slash",
    "co:lon",
    "st*ar",
    "qu\"ote",
    "lt<",
    "gt>",
    "pi|pe",
];
const CONTROL: &[&str] = &["tab\tx", "nl\nx", "bel\u{7}", "nul\u{1}x"];
const TRAILING: &[&str] = &["dot.", "space ", "...", "..x", ".hidden"];
const UNICODE: &[&str] = &[
    "caf\u{e9}",
    "cafe\u{301}",
    "stra\u{df}e",
    "STRASSE",
    "\u{65e5}\u{672c}",
    "\u{1f600}",
    "A",
    "a\u{30a}",
    "\u{e5}",
];

/// What a backend accepts in a path component.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NameRules {
    /// Control characters.
    pub control: bool,
    /// Very long components (`long_len` bytes).
    pub long_len: Option<usize>,
}

impl NameRules {
    /// The memory backend: anything goes.
    pub const MEMORY: NameRules = NameRules {
        control: true,
        long_len: Some(300),
    };
}

/// Draw one component.
pub fn component(r: &SimRng, rules: NameRules) -> String {
    loop {
        let class = r.below(6);
        let s = match class {
            0 => r.pick(PLAIN).to_string(),
            1 => r.pick(META).to_string(),
            2 if rules.control => r.pick(CONTROL).to_string(),
            3 => r.pick(TRAILING).to_string(),
            4 => r.pick(UNICODE).to_string(),
            5 => match rules.long_len {
                Some(n) => "L".repeat(n),
                None => continue,
            },
            _ => continue,
        };
        return s;
    }
}

/// A seed's key space: `dirs` top-level directories, each holding `files`
/// file names (and the same names at the top level), as canonical
/// absolute paths. Names are distinct; with probability `adversarial` each
/// is drawn from the adversarial classes, else from [`PLAIN`].
pub fn key_space(
    r: &SimRng,
    rules: NameRules,
    dirs: usize,
    files: usize,
    adversarial: f64,
) -> (Vec<String>, Vec<String>) {
    let pick = |used: &mut Vec<String>| loop {
        let c = if r.chance(adversarial) {
            component(r, rules)
        } else {
            format!("{}{}", r.pick(PLAIN), used.len())
        };
        if !used.contains(&c) {
            used.push(c.clone());
            return c;
        }
    };
    let mut used = Vec::new();
    let dir_names: Vec<String> = (0..dirs).map(|_| pick(&mut used)).collect();
    let file_names: Vec<String> = (0..files).map(|_| pick(&mut used)).collect();
    let mut dir_paths = Vec::new();
    let mut file_paths = Vec::new();
    for f in &file_names {
        file_paths.push(format!("/{f}"));
    }
    for d in &dir_names {
        dir_paths.push(format!("/{d}"));
        for f in &file_names {
            file_paths.push(format!("/{d}/{f}"));
        }
    }
    (dir_paths, file_paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_and_distinct() {
        let a = key_space(&SimRng::new(5), NameRules::MEMORY, 2, 3, 0.8);
        let b = key_space(&SimRng::new(5), NameRules::MEMORY, 2, 3, 0.8);
        assert_eq!(a, b);
        assert_eq!(a.0.len(), 2);
        assert_eq!(a.1.len(), 3 + 2 * 3);
        let mut f = a.1.clone();
        f.sort();
        f.dedup();
        assert_eq!(f.len(), a.1.len());
    }
}
