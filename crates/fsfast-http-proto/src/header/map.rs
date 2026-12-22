//! The map of header fields.

use std::fmt;
use std::iter::FusedIterator;
use std::ops::Index;
use std::{option, slice, vec};

use bytes::BytesMut;

use super::{HeaderName, HeaderValue};

/// Header fields: names, each with one value or more, in order.
///
/// The names keep the order in which they were first added, and the values of
/// a name are kept, and returned, together. Removing a name moves the last
/// one into its place. This is the order of `http::HeaderMap`, so requests
/// are written as they were with it.
///
/// Fields are found by comparing names one after another: a request has about
/// ten, and that is faster than hashing them. Whoever fills a map from the
/// network has to limit the number of fields, as the client does.
#[derive(Clone, Default)]
pub struct HeaderMap {
    fields: Vec<Field>,
}

/// A name and its values: the first and, seldom, more.
#[derive(Clone, PartialEq)]
struct Field {
    name: HeaderName,
    value: HeaderValue,
    more: Vec<HeaderValue>,
}

impl Field {
    fn values(&self) -> impl Iterator<Item = &HeaderValue> {
        std::iter::once(&self.value).chain(&self.more)
    }
}

mod sealed {
    use super::HeaderName;

    pub trait As {
        /// Whether `name` is this one. Text that is no name is none.
        fn is(&self, name: &HeaderName) -> bool;
        fn text(&self) -> &str;
    }

    pub trait Into {
        fn into_name(self) -> HeaderName;
    }
}

/// What a field can be looked up by: a name, or text in any case.
pub trait AsHeaderName: sealed::As {}

/// What a field can be inserted under: a name, or constant text in any case.
///
/// Constant text that is not a name is a mistake in the program and panics;
/// text from elsewhere goes through [`HeaderName::from_bytes`].
pub trait IntoHeaderName: sealed::Into {}

impl sealed::As for HeaderName {
    fn is(&self, name: &HeaderName) -> bool {
        self == name
    }

    fn text(&self) -> &str {
        self.as_str()
    }
}

impl sealed::As for str {
    fn is(&self, name: &HeaderName) -> bool {
        name == self
    }

    fn text(&self) -> &str {
        self
    }
}

impl sealed::As for String {
    fn is(&self, name: &HeaderName) -> bool {
        name == self.as_str()
    }

    fn text(&self) -> &str {
        self
    }
}

impl<T: sealed::As + ?Sized> sealed::As for &T {
    fn is(&self, name: &HeaderName) -> bool {
        (**self).is(name)
    }

    fn text(&self) -> &str {
        (**self).text()
    }
}

impl AsHeaderName for HeaderName {}
impl AsHeaderName for &HeaderName {}
impl AsHeaderName for &str {}
impl AsHeaderName for String {}
impl AsHeaderName for &String {}

impl sealed::Into for HeaderName {
    fn into_name(self) -> HeaderName {
        self
    }
}

impl sealed::Into for &HeaderName {
    fn into_name(self) -> HeaderName {
        self.clone()
    }
}

impl sealed::Into for &'static str {
    fn into_name(self) -> HeaderName {
        if self.bytes().any(|b| b.is_ascii_uppercase())
            && let Ok(name) = HeaderName::from_bytes(self.as_bytes())
        {
            return name;
        }
        HeaderName::from_static(self)
    }
}

impl IntoHeaderName for HeaderName {}
impl IntoHeaderName for &HeaderName {}
impl IntoHeaderName for &'static str {}

impl HeaderMap {
    /// An empty map.
    #[must_use]
    pub const fn new() -> Self {
        HeaderMap { fields: Vec::new() }
    }

    /// An empty map with room for `names` names.
    #[must_use]
    pub fn with_capacity(names: usize) -> Self {
        HeaderMap {
            fields: Vec::with_capacity(names),
        }
    }

    /// The number of values, which is the number of field lines.
    #[must_use]
    pub fn len(&self) -> usize {
        self.fields.iter().map(|f| 1 + f.more.len()).sum()
    }

    /// The number of different names.
    #[must_use]
    pub fn keys_len(&self) -> usize {
        self.fields.len()
    }

    /// Whether there are no fields.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    fn position(&self, name: &impl AsHeaderName) -> Option<usize> {
        self.fields.iter().position(|f| name.is(&f.name))
    }

    fn find(&self, name: &impl AsHeaderName) -> Option<&Field> {
        self.fields.iter().find(|f| name.is(&f.name))
    }

    fn find_mut(&mut self, name: &impl AsHeaderName) -> Option<&mut Field> {
        self.fields.iter_mut().find(|f| name.is(&f.name))
    }

    fn push(&mut self, name: HeaderName, value: HeaderValue) -> &mut Field {
        self.fields.push_mut(Field {
            name,
            value,
            more: Vec::new(),
        })
    }

    /// The first value of `name`.
    pub fn get(&self, name: impl AsHeaderName) -> Option<&HeaderValue> {
        self.find(&name).map(|f| &f.value)
    }

    /// The first value of `name`, to change it.
    pub fn get_mut(&mut self, name: impl AsHeaderName) -> Option<&mut HeaderValue> {
        self.find_mut(&name).map(|f| &mut f.value)
    }

    /// All values of `name`, in order.
    pub fn get_all(&self, name: impl AsHeaderName) -> GetAll<'_> {
        GetAll(self.find(&name))
    }

    /// The values of `name` as one, joined with `", "` in order: the
    /// combined field value of RFC 9110, 5.2.
    ///
    /// `None` for `Set-Cookie`, however many lines there are: its values
    /// contain commas (`Expires=Wed, 09 Jun 2021`), so nobody could take
    /// them apart again (5.3). Use [`HeaderMap::get_all`].
    pub fn get_combined(&self, name: impl AsHeaderName) -> Option<HeaderValue> {
        let field = self.find(&name).filter(|f| f.name != "set-cookie")?;
        if field.more.is_empty() {
            return Some(field.value.clone());
        }
        let mut octets = BytesMut::from(field.value.as_bytes());
        for v in &field.more {
            octets.extend_from_slice(b", ");
            octets.extend_from_slice(v.as_bytes());
        }
        let mut all = HeaderValue::from_shared(octets.freeze()).ok()?;
        all.set_sensitive(field.values().any(HeaderValue::is_sensitive));
        Some(all)
    }

    /// Whether `name` has a value.
    pub fn contains_key(&self, name: impl AsHeaderName) -> bool {
        self.find(&name).is_some()
    }

    /// Makes `value` the only value of `name` and returns the first of those
    /// it had.
    ///
    /// # Panics
    ///
    /// If `name` is constant text that is no header name.
    pub fn insert(&mut self, name: impl IntoHeaderName, value: HeaderValue) -> Option<HeaderValue> {
        let name = name.into_name();
        if let Some(f) = self.find_mut(&name) {
            f.more = Vec::new();
            return Some(std::mem::replace(&mut f.value, value));
        }
        self.push(name, value);
        None
    }

    /// Adds `value` after the values of `name`; says whether it had any.
    ///
    /// # Panics
    ///
    /// If `name` is constant text that is no header name.
    pub fn append(&mut self, name: impl IntoHeaderName, value: HeaderValue) -> bool {
        let name = name.into_name();
        if let Some(f) = self.find_mut(&name) {
            f.more.push(value);
            return true;
        }
        self.push(name, value);
        false
    }

    /// Removes all values of `name` and returns the first.
    pub fn remove(&mut self, name: impl AsHeaderName) -> Option<HeaderValue> {
        let at = self.position(&name)?;
        // Not `remove`: the order has to be that of `http::HeaderMap`.
        Some(self.fields.swap_remove(at).value)
    }

    /// The place of `name`, to fill it only if it is empty.
    ///
    /// # Panics
    ///
    /// If `name` is constant text that is no header name.
    pub fn entry(&mut self, name: impl IntoHeaderName) -> Entry<'_> {
        Entry {
            name: name.into_name(),
            map: self,
        }
    }

    /// Every value with its name, in order.
    pub fn iter(&self) -> Iter<'_> {
        Iter {
            left: self.len(),
            fields: self.fields.iter(),
            more: None,
        }
    }

    /// Every name once, in order.
    pub fn keys(&self) -> impl Iterator<Item = &HeaderName> {
        self.fields.iter().map(|f| &f.name)
    }
}

/// Sensitive values are not printed.
impl fmt::Debug for HeaderMap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self).finish()
    }
}

/// Equal are maps with the same names, each with the same values in the same
/// order. The order of the names has no meaning (RFC 9110, 5.3).
impl PartialEq for HeaderMap {
    fn eq(&self, other: &Self) -> bool {
        self.fields.len() == other.fields.len()
            && self.fields.iter().all(|f| other.find(&f.name) == Some(f))
    }
}

impl Eq for HeaderMap {}

/// The first value of a name that is known to be there.
///
/// # Panics
///
/// If it is not.
impl<K: AsHeaderName> Index<K> for HeaderMap {
    type Output = HeaderValue;

    fn index(&self, name: K) -> &HeaderValue {
        match self.find(&name) {
            Some(f) => &f.value,
            None => panic!("no header field {:?}", sealed::As::text(&name)),
        }
    }
}

/// Adds each value to those its name has.
impl Extend<(HeaderName, HeaderValue)> for HeaderMap {
    fn extend<I: IntoIterator<Item = (HeaderName, HeaderValue)>>(&mut self, fields: I) {
        for (name, value) in fields {
            self.append(name, value);
        }
    }
}

/// Takes over another map ([`IntoIter`]): its names replace those here, with
/// all their values. A value without a name belongs to the name before it;
/// one that comes before any name belongs to none and is left out, which
/// `IntoIter` never gives.
impl Extend<(Option<HeaderName>, HeaderValue)> for HeaderMap {
    fn extend<I: IntoIterator<Item = (Option<HeaderName>, HeaderValue)>>(&mut self, fields: I) {
        let mut current: Option<HeaderName> = None;
        for (name, value) in fields {
            if let Some(name) = name {
                self.insert(&name, value);
                current = Some(name);
            } else if let Some(name) = &current {
                self.append(name, value);
            }
        }
    }
}

impl FromIterator<(HeaderName, HeaderValue)> for HeaderMap {
    fn from_iter<I: IntoIterator<Item = (HeaderName, HeaderValue)>>(fields: I) -> Self {
        let mut map = HeaderMap::new();
        map.extend(fields);
        map
    }
}

/// The place of a name in a map ([`HeaderMap::entry`]).
#[derive(Debug)]
pub struct Entry<'a> {
    map: &'a mut HeaderMap,
    name: HeaderName,
}

impl<'a> Entry<'a> {
    /// The first value of the name, which is `value` if it had none.
    pub fn or_insert(self, value: HeaderValue) -> &'a mut HeaderValue {
        let Entry { map, name } = self;
        let at = match map.position(&name) {
            Some(at) => at,
            None => {
                map.push(name, value);
                map.fields.len() - 1
            }
        };
        match map.fields.get_mut(at) {
            Some(field) => &mut field.value,
            None => unreachable!("the position of a field that is there"),
        }
    }
}

/// All values of one name ([`HeaderMap::get_all`]).
#[derive(Clone, Copy)]
pub struct GetAll<'a>(Option<&'a Field>);

impl<'a> GetAll<'a> {
    /// The values, in order.
    pub fn iter(&self) -> impl Iterator<Item = &'a HeaderValue> + use<'a> {
        self.into_iter()
    }
}

impl fmt::Debug for GetAll<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(*self).finish()
    }
}

impl<'a> IntoIterator for GetAll<'a> {
    type Item = &'a HeaderValue;
    type IntoIter =
        std::iter::Chain<option::IntoIter<&'a HeaderValue>, slice::Iter<'a, HeaderValue>>;

    fn into_iter(self) -> Self::IntoIter {
        let more = self.0.map_or(&[][..], |f| &f.more);
        self.0.map(|f| &f.value).into_iter().chain(more)
    }
}

/// The fields of a map by reference ([`HeaderMap::iter`]).
#[derive(Clone)]
pub struct Iter<'a> {
    fields: slice::Iter<'a, Field>,
    /// The name whose further values come next.
    more: Option<(&'a HeaderName, slice::Iter<'a, HeaderValue>)>,
    left: usize,
}

impl fmt::Debug for Iter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.clone()).finish()
    }
}

impl<'a> Iterator for Iter<'a> {
    type Item = (&'a HeaderName, &'a HeaderValue);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some((name, values)) = &mut self.more
            && let Some(value) = values.next()
        {
            self.left -= 1;
            return Some((name, value));
        }
        let f = self.fields.next()?;
        self.more = Some((&f.name, f.more.iter()));
        self.left -= 1;
        Some((&f.name, &f.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl ExactSizeIterator for Iter<'_> {}
impl FusedIterator for Iter<'_> {}

impl<'a> IntoIterator for &'a HeaderMap {
    type Item = (&'a HeaderName, &'a HeaderValue);
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// The fields of a map by value: the first value of a name comes with the
/// name, the others without.
#[derive(Debug)]
pub struct IntoIter {
    fields: vec::IntoIter<Field>,
    more: vec::IntoIter<HeaderValue>,
}

impl Iterator for IntoIter {
    type Item = (Option<HeaderName>, HeaderValue);

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(value) = self.more.next() {
            return Some((None, value));
        }
        let f = self.fields.next()?;
        self.more = f.more.into_iter();
        Some((Some(f.name), f.value))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.fields.len() + self.more.len(), None)
    }
}

impl FusedIterator for IntoIter {}

impl IntoIterator for HeaderMap {
    type Item = (Option<HeaderName>, HeaderValue);
    type IntoIter = IntoIter;

    fn into_iter(self) -> IntoIter {
        IntoIter {
            fields: self.fields.into_iter(),
            more: Vec::new().into_iter(),
        }
    }
}

impl fmt::Debug for Field {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: ", self.name)?;
        f.debug_list().entries(self.values()).finish()
    }
}
