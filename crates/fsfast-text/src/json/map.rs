//! The members of an object.

use std::borrow::Cow;
use std::fmt;

use super::Value;

/// A member: its name and its value.
pub(super) type Member<'a> = (Cow<'a, str>, Value<'a>);

/// An object: names, each once, with their values, in the order of the names
/// (compared byte by byte, unescaped, without normalisation).
///
/// A sorted vector: a lookup is a binary search, an insertion at the end is
/// constant time and one elsewhere moves the members after it.
#[derive(Clone, Default, PartialEq)]
pub struct Map<'a>(Vec<Member<'a>>);

impl<'a> Map<'a> {
    /// An object without members.
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// The members in the order of the text, taken off the end of `stack`
    /// from `base` on. Of equal names the last one stays.
    pub(super) fn from_stack(stack: &mut Vec<Member<'a>>, base: usize) -> Self {
        let members = stack.get_mut(base..).unwrap_or_default();
        let sorted = members.is_sorted_by(|(a, _), (b, _)| a < b);
        if !sorted {
            // Stable, so equal names stay in the order of the text.
            members.sort_by(|(a, _), (b, _)| a.cmp(b));
        }
        if sorted
            || members
                .windows(2)
                .all(|w| !matches!(w, [(a, _), (b, _)] if a == b))
        {
            // One allocation of the right size.
            return Self(stack.drain(base..).collect());
        }
        let mut out: Vec<Member<'a>> = Vec::with_capacity(members.len());
        for member in stack.drain(base..) {
            match out.last_mut() {
                Some(last) if last.0 == member.0 => *last = member,
                _ => out.push(member),
            }
        }
        Self(out)
    }

    fn position(&self, name: &str) -> Result<usize, usize> {
        self.0.binary_search_by(|(n, _)| (**n).cmp(name))
    }

    /// The number of members.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether there are no members.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The value of `name`.
    pub fn get(&self, name: &str) -> Option<&Value<'a>> {
        let i = self.position(name).ok()?;
        self.0.get(i).map(|(_, v)| v)
    }

    /// Whether there is a member `name`.
    pub fn contains_key(&self, name: &str) -> bool {
        self.position(name).is_ok()
    }

    /// Set the value of `name` and return the one it had.
    pub fn insert(
        &mut self,
        name: impl Into<Cow<'a, str>>,
        value: impl Into<Value<'a>>,
    ) -> Option<Value<'a>> {
        let (name, value) = (name.into(), value.into());
        // Names that arrive in order need no search.
        if self.0.last().is_none_or(|(last, _)| *last < name) {
            self.0.push((name, value));
            return None;
        }
        match self.position(&name) {
            Ok(i) => self
                .0
                .get_mut(i)
                .map(|(_, old)| std::mem::replace(old, value)),
            Err(i) => {
                self.0.insert(i, (name, value));
                None
            }
        }
    }

    /// Take the member `name` out and return its value.
    pub fn remove(&mut self, name: &str) -> Option<Value<'a>> {
        let i = self.position(name).ok()?;
        Some(self.0.remove(i).1)
    }

    /// The members in the order of their names.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = (&str, &Value<'a>)> {
        self.0.iter().map(|(n, v)| (&**n, v))
    }

    /// The same object with no reference to the parsed text.
    pub fn into_owned(self) -> Map<'static> {
        Map(self
            .0
            .into_iter()
            .map(|(n, v)| (Cow::Owned(n.into_owned()), v.into_owned()))
            .collect())
    }
}

impl<'a> IntoIterator for Map<'a> {
    type Item = (Cow<'a, str>, Value<'a>);
    type IntoIter = std::vec::IntoIter<Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

/// Of equal names the last one stays.
impl<'a, N: Into<Cow<'a, str>>, V: Into<Value<'a>>> FromIterator<(N, V)> for Map<'a> {
    fn from_iter<I: IntoIterator<Item = (N, V)>>(members: I) -> Self {
        let mut members = members
            .into_iter()
            .map(|(n, v)| (n.into(), v.into()))
            .collect();
        Self::from_stack(&mut members, 0)
    }
}

/// The names, and the shape of the values (see [`Value`]).
impl fmt::Debug for Map<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.iter()).finish()
    }
}
