//! The reply to `FEAT` (RFC 2389) and what it says about listings
//! (RFC 3659, 7.8 and 7.9).

use super::Reply;

/// The facts a listing cannot do without: `info` and `ls` are built of them.
const NEEDED: [&str; 3] = ["type", "size", "modify"];

/// What a server says it supports.
#[derive(Debug, Clone, Default)]
pub struct Features {
    /// Label in upper case, parameters as sent.
    list: Vec<(String, String)>,
}

/// One entry of the fact list in the `MLST` feature line.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fact {
    /// Name as the server wrote it.
    name: String,
    /// Sent unless `OPTS MLST` says otherwise (the asterisk).
    default: bool,
}

/// How directories are listed on a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listing {
    /// `MLSD` and `MLST`, with the facts sent by default.
    Mlsd,
    /// `MLSD` and `MLST`, after `OPTS MLST` with this argument.
    MlsdAfterOpts(String),
    /// `LIST`: the server has no `MLST`, or one without the `type` fact.
    List,
}

impl Features {
    /// Read the 211 reply to `FEAT`. A one-line 211 and an error reply give
    /// an empty list; that a feature is absent never proves that the server
    /// refuses it (RFC 2389, 3.2).
    pub fn from_reply(reply: &Reply) -> Features {
        if reply.code() != 211 {
            return Features::default();
        }
        let list = reply.inner_lines().iter().filter_map(|line| {
            // Exactly one space of indentation; a second one would make the
            // label empty.
            let line = String::from_utf8_lossy(line.strip_prefix(b" ")?).into_owned();
            let (label, parameters) = line.split_once(' ').unwrap_or((&line, ""));
            (!label.is_empty()).then(|| (label.to_ascii_uppercase(), parameters.to_owned()))
        });
        Features {
            list: list.collect(),
        }
    }

    /// The parameters of `label` (given in upper case), if it is listed.
    pub fn get(&self, label: &str) -> Option<&str> {
        let entry = self.list.iter().find(|(l, _)| l == label)?;
        Some(&entry.1)
    }

    /// The fact list of the `MLST` line.
    fn facts(&self) -> Vec<Fact> {
        let names = self.get("MLST").unwrap_or_default().split(';');
        names
            .map(str::trim)
            .filter(|f| !f.is_empty())
            .map(|f| Fact {
                name: f.trim_end_matches('*').to_owned(),
                default: f.ends_with('*'),
            })
            .collect()
    }

    /// Choose how to list. A server that has `type`, `size` or `modify` but
    /// does not send it by default is asked to, in addition to what it sends
    /// anyway (`OPTS MLST` replaces the selection).
    pub fn listing(&self) -> Listing {
        let facts = self.facts();
        let needed = |f: &Fact| NEEDED.iter().any(|n| f.name.eq_ignore_ascii_case(n));
        if !facts.iter().any(|f| f.name.eq_ignore_ascii_case("type")) {
            return Listing::List;
        }
        if facts.iter().all(|f| f.default || !needed(f)) {
            return Listing::Mlsd;
        }
        let wanted = facts.iter().filter(|f| f.default || needed(f));
        Listing::MlsdAfterOpts(wanted.map(|f| format!("{};", f.name)).collect())
    }
}
