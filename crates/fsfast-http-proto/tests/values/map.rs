//! `HeaderMap` against `http::HeaderMap`
//! (docs/phases/http-client-plan.md, test B3).

use super::generator::Rng;
use fsfast_http_proto::header::{HeaderMap, HeaderName, HeaderValue};

fn name(n: &str) -> HeaderName {
    HeaderName::from_bytes(n.as_bytes()).unwrap()
}

fn value(v: &str) -> HeaderValue {
    HeaderValue::from_str(v).unwrap()
}

/// Both maps, driven through the same operations.
#[derive(Default, Clone)]
struct Pair {
    ours: HeaderMap,
    theirs: http::HeaderMap,
}

const NAMES: [&str; 9] = [
    "host",
    "Content-Type",
    "content-length",
    "Set-Cookie",
    "x-amz-date",
    "X-Amz-Meta-A",
    "x-amz-meta-b",
    "etag",
    "x-ms-version",
];

impl Pair {
    /// One random operation; its description for the failure message.
    fn step(&mut self, rng: &mut Rng, n: usize) -> String {
        let key = rng.pick(&NAMES);
        let text = format!("v{n}");
        let (k, v) = (name(key), value(&text));
        let hk = http::HeaderName::from_bytes(key.as_bytes()).unwrap();
        let hv = http::HeaderValue::from_str(&text).unwrap();
        let same = |a: Option<HeaderValue>, b: Option<http::HeaderValue>| {
            assert_eq!(
                a.as_ref().map(|v| v.as_bytes()),
                b.as_ref().map(|v| v.as_bytes())
            );
        };
        match rng.below(12) {
            0..=2 => {
                same(self.ours.insert(k, v), self.theirs.insert(hk, hv));
                format!("insert {key} {text}")
            }
            3..=6 => {
                assert_eq!(self.ours.append(k, v), self.theirs.append(hk, hv));
                format!("append {key} {text}")
            }
            7 | 8 => {
                same(self.ours.remove(key), self.theirs.remove(key));
                format!("remove {key}")
            }
            9 => {
                let a = self.ours.entry(k).or_insert(v).as_bytes().to_vec();
                let b = self.theirs.entry(hk).or_insert(hv).as_bytes().to_vec();
                assert_eq!(a, b);
                format!("entry {key} or_insert {text}")
            }
            10 => {
                // A whole map on top: its names replace ours.
                let mut top = Pair::default();
                for i in 0..rng.below(4) {
                    let key = rng.pick(&NAMES);
                    let text = format!("{text}-{i}");
                    top.ours.append(name(key), value(&text));
                    let hk = http::HeaderName::from_bytes(key.as_bytes()).unwrap();
                    top.theirs
                        .append(hk, http::HeaderValue::from_str(&text).unwrap());
                }
                let what = format!("extend with {:?}", top.theirs);
                self.ours.extend(top.ours);
                self.theirs.extend(top.theirs);
                what
            }
            _ => {
                // Named pairs: added to what is there.
                self.ours.extend([(k, v)]);
                self.theirs.extend([(hk, hv)]);
                format!("extend with ({key}, {text})")
            }
        }
    }

    fn compare(&self, log: &[String]) {
        let ours: Vec<_> = self
            .ours
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_bytes()))
            .collect();
        let theirs: Vec<_> = self
            .theirs
            .iter()
            .map(|(n, v)| (n.as_str(), v.as_bytes()))
            .collect();
        assert_eq!(ours, theirs, "iteration after {log:#?}");
        assert_eq!(self.ours.iter().size_hint(), (ours.len(), Some(ours.len())));
        assert_eq!(self.ours.len(), self.theirs.len());
        assert_eq!(self.ours.is_empty(), self.theirs.is_empty());
        let keys: Vec<_> = self.ours.keys().map(HeaderName::as_str).collect();
        let their_keys: Vec<_> = self.theirs.keys().map(|n| n.as_str()).collect();
        assert_eq!(keys, their_keys, "names after {log:#?}");
        for n in NAMES {
            let first = self.ours.get(n).map(HeaderValue::as_bytes);
            assert_eq!(first, self.theirs.get(n).map(|v| v.as_bytes()));
            assert_eq!(self.ours.contains_key(n), self.theirs.contains_key(n));
            let all: Vec<_> = self.ours.get_all(n).iter().map(|v| v.as_bytes()).collect();
            let their_all: Vec<_> = self
                .theirs
                .get_all(n)
                .iter()
                .map(|v| v.as_bytes())
                .collect();
            assert_eq!(all, their_all, "values of {n} after {log:#?}");
        }
        assert_eq!(format!("{:?}", self.ours), format!("{:?}", self.theirs));
        // By value: a name for the first of its values, none for the rest.
        let moved: Vec<_> = self.ours.clone().into_iter().collect();
        let their_moved: Vec<_> = self.theirs.clone().into_iter().collect();
        assert_eq!(moved.len(), their_moved.len());
        for ((n, v), (tn, tv)) in moved.iter().zip(&their_moved) {
            assert_eq!(
                n.as_ref().map(HeaderName::as_str),
                tn.as_ref().map(|n| n.as_str())
            );
            assert_eq!(v.as_bytes(), tv.as_bytes());
        }
    }
}

// plan: B3
// spec: none
// The order in which the signers (SigV4, SharedKey) and the wire see the
// fields is that of the map in use until now, after any operations.
#[test]
fn b3_the_map_behaves_as_the_http_crates() {
    let mut largest = 0;
    for seed in 0..400 {
        let mut rng = Rng::new(seed);
        let mut maps = Pair::default();
        let mut log = vec![format!("seed {seed}")];
        for n in 0..40 {
            log.push(maps.step(&mut rng, n));
            maps.compare(&log);
        }
        largest = largest.max(maps.ours.len());
    }
    assert!(largest > 9, "no map ever held a repeated name");
}

// plan: B3
// spec: RFC9110:5.3:6
// RFC 9110, 5.3: the order of field lines with different names "is not
// significant". Equality compares the values of each name in order and not
// the order of the names, as the `http` crate does.
#[test]
fn b3_equality() {
    let build = |fields: &[(&str, &str)]| {
        let mut p = Pair::default();
        for (n, v) in fields {
            p.ours.append(name(n), value(v));
            p.theirs.append(
                http::HeaderName::from_bytes(n.as_bytes()).unwrap(),
                http::HeaderValue::from_str(v).unwrap(),
            );
        }
        p
    };
    let maps = [
        build(&[]),
        build(&[("a", "1"), ("b", "2"), ("a", "3")]),
        build(&[("b", "2"), ("a", "1"), ("a", "3")]),
        build(&[("a", "3"), ("b", "2"), ("a", "1")]),
        build(&[("a", "1"), ("b", "2"), ("c", "3")]),
        build(&[("a", "1"), ("b", "2")]),
        build(&[("a", "1"), ("a", "3"), ("a", "2")]),
    ];
    for (i, a) in maps.iter().enumerate() {
        for (j, b) in maps.iter().enumerate() {
            assert_eq!(a.ours == b.ours, a.theirs == b.theirs, "{i} {j}");
        }
    }
    assert!(maps[1].ours == maps[2].ours && maps[1].ours != maps[3].ours);
    for n in ["a", "b"] {
        let values = |m: &Pair| -> Vec<_> { m.ours.get_all(n).iter().cloned().collect() };
        assert_eq!(values(&maps[1]), values(&maps[2]), "{n}");
    }
}

// plan: B3
// spec: RFC9110:5.2:1 RFC9110:5.2:2 RFC9110:5.2:3 RFC9110:5.3:1 RFC9110:5.3:2
// RFC 9110, 5.2 "Field Lines and Combined Field Value" and its example;
// 5.3 "Field Order": the lines stay apart in the map and are combined on
// request, in order, with comma SP.
#[test]
fn b3_field_lines_combine_in_order() {
    let mut m = HeaderMap::new();
    m.append("Example-Field", value("Foo, Bar"));
    assert_eq!(m.get("example-field").unwrap(), "Foo, Bar");
    assert_eq!(m.get_combined("example-field").unwrap(), "Foo, Bar");
    m.append("Example-Field", value("Baz"));
    let lines: Vec<_> = m.get_all("example-field").iter().collect();
    assert_eq!(lines, ["Foo, Bar", "Baz"]);
    assert_eq!(m.get("example-field").unwrap(), "Foo, Bar");
    assert_eq!(m.get_combined("Example-Field").unwrap(), "Foo, Bar, Baz");
    assert!(m.get_combined("other").is_none());
}

// plan: B3
// spec: RFC9110:5.3:5
// RFC 9110, 5.3: Set-Cookie lines cannot be combined without changing them;
// each stays a line of its own.
#[test]
fn b3_set_cookie_lines_stay_apart() {
    let mut m = HeaderMap::new();
    let lines = ["a=1; Expires=Wed, 09 Jun 2021 10:18:14 GMT", "b=2"];
    for l in lines {
        m.append("set-cookie", value(l));
    }
    let got: Vec<_> = m.get_all("Set-Cookie").iter().collect();
    assert_eq!(got, lines);
    assert_eq!(m.iter().count(), 2);
    // Neither several lines nor one are offered as a list.
    assert!(m.get_combined("Set-Cookie").is_none());
    m.insert("set-cookie", value("c=3"));
    assert!(m.get_combined("set-cookie").is_none());
    assert_eq!(m.get("set-cookie").unwrap(), "c=3");
}

// plan: B3
// spec: none
// `Extend` takes what `into_iter` of a map gives, where the first value of a
// name comes with it. A value before any name belongs to none and is left
// out (the `http` crate panics); it never lands on a field of the map.
#[test]
fn b3_values_before_any_name_are_left_out() {
    let mut m = HeaderMap::new();
    m.insert("a", value("1"));
    m.extend([
        (None, value("lost")),
        (Some(name("b")), value("2")),
        (None, value("3")),
    ]);
    let got: Vec<_> = m.iter().map(|(n, v)| format!("{n}={v:?}")).collect();
    assert_eq!(got, ["a=\"1\"", "b=\"2\"", "b=\"3\""]);
}

// plan: B3
// spec: none
// A name that is not a token is in no map (`http` crate: the same), and a
// constant name that is none is a mistake in the program.
#[test]
fn b3_invalid_names() {
    let mut m = HeaderMap::new();
    m.insert("X-A", value("1"));
    assert_eq!(m["x-a"], "1");
    for bad in ["", "x a", "x-a\r\n", "x-a:"] {
        assert!(m.get(bad).is_none() && !m.contains_key(bad), "{bad:?}");
        assert!(m.get_all(bad).iter().next().is_none());
        assert!(m.remove(bad).is_none());
        let insert = || HeaderMap::new().insert(bad, HeaderValue::from_static("1"));
        assert!(std::panic::catch_unwind(insert).is_err(), "{bad:?}");
    }
    assert!(std::panic::catch_unwind(|| m["missing"].clone()).is_err());
}
