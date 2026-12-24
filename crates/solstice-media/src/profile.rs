//! The image profile: where, in the image placed in main store, the machine acts.
//!
//! The machine's code names ROLES -- "the I/O presence latch's first reader", "a message to the
//! service processor" -- and never the image's own names.  The role table (`roles.toml`, data)
//! maps each role to how the image's site is FOUND: the function it is in (a name from the
//! image's traceback tables, found in whichever placed object keeps it) and the RULE that
//! recognises the site by the shape of the function's code ([`crate::site_rules`]).
//! [`Resolver`] derives every role's site from the image actually placed, the same way on every
//! load-source copy and every release, and refuses a role whose rule does not find exactly one
//! site: a site that is not in this copy, or a shape that does not identify it, is a run that
//! must not start, never a guess.  The operands the machine uses at a site (a register, a field
//! offset, a table-of-contents slot) are read off the same code, per copy, not declared.
//!
//! The resolver reads the placed image through a [`PlacedImage`]: the real ranges of the
//! functions whose name starts with a prefix (and the object each lies in), and the bytes of
//! main store.
//!
//! Nothing here names an address: every address is the answer to a role, in the copy placed.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::Path;
use std::sync::OnceLock;

use solstice_formats::toml::{self, Table, Value};

use crate::site_rules::{self, RuleRole, Site};

/// The role table shipped with the machine.
pub(crate) const DEFAULT_TABLE: &str = include_str!("../roles/roles.toml");
/// What a profile loaded from the shipped table gives as its path.
pub const SHIPPED: &str = "roles.toml";

/// A role table that does not load, or a role the placed image does not hold exactly once.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileError(pub String);

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ProfileError {}

fn err<T>(message: String) -> Result<T, ProfileError> {
    Err(ProfileError(message))
}

/// What a role is found by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One instruction in the placed image, found by its function and its rule.
    Site,
    /// As a site, in the code the link loader pages in from the load source rather than in a
    /// placed object: one site in each function of the name, at an effective address.
    LinkedSite,
    /// Every instruction of the functions whose name starts with the role's symbol.
    Function,
    /// No site: the behaviour is keyed by a primary opcode.
    Opcode,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Site, Kind::LinkedSite, Kind::Function, Kind::Opcode];

    pub fn name(self) -> &'static str {
        match self {
            Kind::Site => "site",
            Kind::LinkedSite => "linked_site",
            Kind::Function => "function",
            Kind::Opcode => "opcode",
        }
    }
}

/// The keys a role's row may carry.
pub const ROW_KEYS: [&str; 6] = ["kind", "symbol", "rule", "params", "opcode", "purpose"];

/// One row of the role table.
#[derive(Clone, Debug, PartialEq)]
pub struct Role {
    pub name: String,
    pub kind: Kind,
    /// The function's name (a prefix).
    pub symbol: Option<String>,
    /// A site: the rule that finds it.
    pub rule: Option<String>,
    /// The rule's parameters.
    pub params: BTreeMap<String, i64>,
    /// Kind `opcode`: the primary opcode.
    pub opcode: Option<u32>,
    pub purpose: String,
}

impl Role {
    /// What the role's rule is handed.
    pub fn rule_role(&self) -> RuleRole<'_> {
        RuleRole { name: &self.name, symbol: self.symbol.as_deref().unwrap_or(""), params: &self.params }
    }

    /// A rule's integer parameter.
    pub fn param(&self, key: &str) -> Result<i64, ProfileError> {
        match self.params.get(key) {
            Some(v) => Ok(*v),
            None => err(format!("role {}: no parameter {key}", self.name)),
        }
    }

    fn from_row(name: &str, row: &Table) -> Result<Role, ProfileError> {
        let text = |key: &str| -> Result<Option<String>, ProfileError> {
            match row.get(key) {
                None => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(v) => err(format!("role {name}: `{key}` is a {}, not a string", v.kind())),
            }
        };
        let kinds: Vec<&str> = Kind::ALL.iter().map(|k| k.name()).collect();
        let kind = match row.get("kind").and_then(Value::as_str) {
            Some(k) => match Kind::ALL.iter().find(|x| x.name() == k) {
                Some(k) => *k,
                None => return err(format!("role {name}: kind {k:?} is not one of {}", kinds.join(", "))),
            },
            None => return err(format!("role {name}: kind (none) is not one of {}", kinds.join(", "))),
        };
        if row.contains_key("object") {
            return err(format!(
                "role {name}: a role names no object: its function is found by its name in whichever placed object keeps it"
            ));
        }
        let mut unknown: Vec<&str> = row.keys().filter(|k| !ROW_KEYS.contains(k)).collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            return err(format!("role {name}: unknown key(s) {}", unknown.join(", ")));
        }
        let mut params = BTreeMap::new();
        match row.get("params") {
            None => {}
            Some(Value::Table(t)) => {
                for (k, v) in t.iter() {
                    match v.as_integer() {
                        Some(n) => {
                            params.insert(k.to_string(), n);
                        }
                        None => return err(format!("role {name}: parameter {k} is a {}, not an integer", v.kind())),
                    }
                }
            }
            Some(v) => return err(format!("role {name}: `params` is a {}, not a table", v.kind())),
        }
        let opcode = match row.get("opcode") {
            None => None,
            Some(v) => match v.as_integer().and_then(|n| u32::try_from(n).ok()) {
                Some(n) => Some(n),
                None => return err(format!("role {name}: `opcode` is not a primary opcode")),
            },
        };
        let role = Role {
            name: name.to_string(),
            kind,
            symbol: text("symbol")?,
            rule: text("rule")?,
            params,
            opcode,
            purpose: text("purpose")?.unwrap_or_default(),
        };
        if matches!(kind, Kind::Site | Kind::LinkedSite | Kind::Function) && role.symbol.as_deref().unwrap_or("").is_empty() {
            return err(format!("role {name}: a {} needs a symbol", kind.name()));
        }
        if matches!(kind, Kind::Site | Kind::LinkedSite) {
            let rule = role.rule.as_deref().unwrap_or("");
            if !site_rules::is_rule(rule) {
                return err(format!(
                    "role {name}: rule {} is not one of {}",
                    role.rule.as_ref().map_or("(none)".to_string(), |r| format!("{r:?}")),
                    site_rules::rule_names().join(", ")
                ));
            }
            let missing: Vec<&str> =
                site_rules::parameters(rule).iter().copied().filter(|k| !role.params.contains_key(*k)).collect();
            if !missing.is_empty() {
                return err(format!("role {name}: rule {rule} needs the parameter(s) {}", missing.join(", ")));
            }
        } else if role.rule.is_some() {
            return err(format!("role {name}: a {} has no rule", kind.name()));
        }
        if kind == Kind::Opcode && role.opcode.is_none() {
            return err(format!("role {name}: an opcode role needs `opcode`"));
        }
        Ok(role)
    }
}

/// The role table, loaded: the roles in the table's order, the medium's constants and the
/// image's layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    roles: Vec<Role>,
    pub media: Table,
    pub image: Table,
    /// Where the table was read from: a file, or [`SHIPPED`].
    pub path: String,
}

impl Profile {
    /// A profile from a role table's text.
    pub fn from_text(text: &str, path: &str) -> Result<Profile, ProfileError> {
        let data = toml::parse(text).map_err(|e| ProfileError(format!("the role table {path} does not load: {e}")))?;
        let mut roles = Vec::new();
        if let Some(rows) = data.table("roles") {
            for (name, row) in rows.iter() {
                match row {
                    Value::Table(row) => roles.push(Role::from_row(name, row)?),
                    other => return err(format!("role {name}: a {} is not a row", other.kind())),
                }
            }
        }
        if roles.is_empty() {
            return err(format!("the role table {path} has no roles"));
        }
        let section = |key: &str| data.table(key).cloned().unwrap_or_default();
        Ok(Profile { roles, media: section("media"), image: section("image"), path: path.to_string() })
    }

    /// A profile from a role table file.
    pub fn load(path: &Path) -> Result<Profile, ProfileError> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| ProfileError(format!("the role table {} does not load: {e}", path.display())))?;
        Profile::from_text(&text, &path.display().to_string())
    }

    /// The role `name`.
    pub fn role(&self, name: &str) -> Result<&Role, ProfileError> {
        match self.roles.iter().find(|r| r.name == name) {
            Some(r) => Ok(r),
            None => err(format!("no role {name:?} in the role table {}", self.path)),
        }
    }

    pub fn contains(&self, name: &str) -> bool {
        self.roles.iter().any(|r| r.name == name)
    }

    /// Every role, in the table's order.
    pub fn roles(&self) -> &[Role] {
        &self.roles
    }

    pub fn of_kind(&self, kind: Kind) -> impl Iterator<Item = &Role> {
        self.roles.iter().filter(move |r| r.kind == kind)
    }

    /// Every image name the table carries (the lookup keys), sorted.
    pub fn symbols(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.roles.iter().filter_map(|r| r.symbol.as_deref()).collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    /// A constant of the medium (`[media]`).
    pub fn medium(&self, key: &str) -> Result<&str, ProfileError> {
        match self.media.get(key).and_then(Value::as_str) {
            Some(v) => Ok(v),
            None => err(format!("no media constant {key:?} in the role table {}", self.path)),
        }
    }

    /// One of the image's layout tables (`[image.layout]`, `[image.requests]`,
    /// `[image.load_source]`, `[image.self_description]`, `[image.console]`).
    pub fn layout(&self, section: &str) -> Result<Layout<'_>, ProfileError> {
        match self.image.table(section) {
            Some(table) => Ok(Layout { table, name: format!("image.{section}"), path: &self.path }),
            None => err(format!("no [image.{section}] in the role table {}", self.path)),
        }
    }

    /// The image's own table (`[image]`).
    pub fn image(&self) -> Layout<'_> {
        Layout { table: &self.image, name: "image".to_string(), path: &self.path }
    }
}

/// The shipped role table, loaded once.
pub fn default() -> &'static Profile {
    static DEFAULT: OnceLock<Profile> = OnceLock::new();
    DEFAULT.get_or_init(|| Profile::from_text(DEFAULT_TABLE, SHIPPED).expect("the shipped role table loads"))
}

/// `text` without the white space at its ends (the separators 0x1c..0x1f count as white space),
/// the one trimming every reader of the image's text uses.
pub(crate) fn trimmed(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// One table of the image's layout, read by key with a refusal that names the key.
#[derive(Clone, Debug)]
pub struct Layout<'a> {
    table: &'a Table,
    name: String,
    path: &'a str,
}

impl<'a> Layout<'a> {
    pub fn table(&self) -> &'a Table {
        self.table
    }

    fn missing<T>(&self, key: &str, what: &str) -> Result<T, ProfileError> {
        err(format!("[{}] of the role table {} has no {what} `{key}`", self.name, self.path))
    }

    /// The unsigned integer under `key`.
    pub fn int(&self, key: &str) -> Result<u64, ProfileError> {
        match self.table.get(key).and_then(Value::as_u64) {
            Some(v) => Ok(v),
            None => self.missing(key, "integer"),
        }
    }

    /// The string under `key`.
    pub fn text(&self, key: &str) -> Result<&'a str, ProfileError> {
        match self.table.get(key).and_then(Value::as_str) {
            Some(v) => Ok(v),
            None => self.missing(key, "string"),
        }
    }

    /// The array of unsigned integers under `key`.
    pub fn ints(&self, key: &str) -> Result<Vec<u64>, ProfileError> {
        match self.table.get(key).and_then(Value::as_array) {
            Some(a) => a.iter().map(|v| v.as_u64().ok_or(())).collect::<Result<_, _>>().or_else(|_| self.missing(key, "array of integers")),
            None => self.missing(key, "array of integers"),
        }
    }

    /// The table under `key`.
    pub fn sub(&self, key: &str) -> Result<Layout<'a>, ProfileError> {
        match self.table.table(key) {
            Some(table) => Ok(Layout { table, name: format!("{}.{key}", self.name), path: self.path }),
            None => self.missing(key, "table"),
        }
    }
}

// ---- deriving the sites -------------------------------------------------------------------------

/// A function's real range `(lo, hi)`, hi exclusive, and the label of the object it lies in.
pub type FunctionRange = (u64, u64, Option<String>);

/// The image placed in main store, as the resolver reads it.
pub trait PlacedImage {
    /// (lo, hi, object) of every function whose name starts with `prefix`: its real range (hi
    /// exclusive) and the label of the object it lies in, when that is known.
    fn ranges(&self, prefix: &str) -> Vec<FunctionRange>;
    /// `n` bytes of main store at `real`, or `None` when they cannot be read.
    fn read(&self, real: u64, n: usize) -> Option<Vec<u8>>;
}

/// "a, b" of the candidates, or "none".
fn candidates(c: &[u64]) -> String {
    if c.is_empty() {
        "none".to_string()
    } else {
        c.iter().map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(", ")
    }
}

/// Every role of a profile, derived from one placed image.
///
/// [`Resolver::found`] is a site role's [`Site`] (its rule applied to the functions its symbol
/// names, in any placed object), [`Resolver::site`] its real address, [`Resolver::function`]
/// the ranges of a function role; each is derived once and kept.  [`Resolver::derive_all`]
/// derives every site role and stops at the first that does not find exactly one site, naming
/// the role, its functions (and the objects they are in) and the candidates.
pub struct Resolver<'a> {
    pub profile: &'a Profile,
    image: &'a dyn PlacedImage,
    sites: HashMap<String, Site>,
    functions: HashMap<String, Vec<FunctionRange>>,
}

impl<'a> Resolver<'a> {
    pub fn new(profile: &'a Profile, image: &'a dyn PlacedImage) -> Self {
        Resolver { profile, image, sites: HashMap::new(), functions: HashMap::new() }
    }

    /// `n` bytes of the placed image at `real`.
    pub fn read(&self, real: u64, n: usize) -> Option<Vec<u8>> {
        self.image.read(real, n)
    }

    fn rows(&mut self, name: &str) -> Result<&[FunctionRange], ProfileError> {
        if !self.functions.contains_key(name) {
            let role = self.profile.role(name)?;
            if !matches!(role.kind, Kind::Site | Kind::Function) {
                return err(format!("role {name} has no function (kind {})", role.kind.name()));
            }
            let got = self.image.ranges(role.symbol.as_deref().unwrap_or(""));
            self.functions.insert(name.to_string(), got);
        }
        Ok(&self.functions[name])
    }

    /// (lo, hi) of every function the role names, in any placed object, in the image's order.
    pub fn function(&mut self, name: &str) -> Result<Vec<(u64, u64)>, ProfileError> {
        Ok(self.rows(name)?.iter().map(|(lo, hi, _)| (*lo, *hi)).collect())
    }

    /// The functions the role names, with the object each is in, for a refusal.
    fn named(&mut self, name: &str) -> Result<String, ProfileError> {
        let shown: Vec<String> = self
            .rows(name)?
            .iter()
            .map(|(lo, hi, obj)| format!("{lo:#x}..{hi:#x} in {}", obj.as_deref().unwrap_or("no object")))
            .collect();
        Ok(if shown.is_empty() { "no function".to_string() } else { shown.join(", ") })
    }

    /// The one function the role names; refused unless there is exactly one.
    pub fn sole_function(&mut self, name: &str) -> Result<(u64, u64), ProfileError> {
        let got = self.function(name)?;
        if got.len() != 1 {
            let symbol = self.profile.role(name)?.symbol.clone().unwrap_or_default();
            return err(format!(
                "{name}: {} function(s) named {symbol} in the placed image, expected exactly 1 ({})",
                got.len(),
                self.named(name)?
            ));
        }
        Ok(got[0])
    }

    /// The site role `name`, derived from the placed image.
    pub fn found(&mut self, name: &str) -> Result<&Site, ProfileError> {
        if !self.sites.contains_key(name) {
            let profile = self.profile;
            let role = profile.role(name)?;
            if role.kind != Kind::Site {
                return err(format!("role {name} is a {}, not a site", role.kind.name()));
            }
            let functions = self.function(name)?;
            let image = self.image;
            let read = |real: u64, n: usize| image.read(real, n);
            match site_rules::apply(&role.rule_role(), role.rule.as_deref().unwrap_or(""), functions, &read) {
                Ok(site) => {
                    self.sites.insert(name.to_string(), site);
                }
                Err(e) => {
                    return err(format!(
                        "{name}: {} in {} ({}); candidates: {}",
                        e.why,
                        role.symbol.as_deref().unwrap_or(""),
                        self.named(name)?,
                        candidates(&e.candidates)
                    ))
                }
            }
        }
        Ok(&self.sites[name])
    }

    /// (role, site) for every site role, in the table's order.
    pub fn derive_all(&mut self) -> Result<Vec<(String, Site)>, ProfileError> {
        let names: Vec<String> = self.profile.of_kind(Kind::Site).map(|r| r.name.clone()).collect();
        names.into_iter().map(|name| self.found(&name).map(|s| (name, s.clone()))).collect()
    }
}

/// A linked site (kind `linked_site`): its rule applied to each function the role's symbol
/// names in the code the link loader pages in -- `functions` is [(the function's effective
/// address, its code)] as the load source keeps it.  The load source may keep more than one
/// function of the name (a module kept twice); the rule must find exactly one site in each, and
/// the sites must ask for the same register and value, or the role is refused.  Returns the
/// sites, one per function, in the order given.
pub fn derive_linked(role: &Role, functions: &[(u64, Vec<u8>)]) -> Result<Vec<Site>, ProfileError> {
    let symbol = role.symbol.as_deref().unwrap_or("");
    if functions.is_empty() {
        return err(format!("{}: the load source's linked code keeps no function named {symbol}", role.name));
    }
    let mut sites = Vec::new();
    for (ea, code) in functions {
        let (ea, code) = (*ea, code.as_slice());
        let read = move |at: u64, n: usize| -> Option<Vec<u8>> {
            let off = usize::try_from(at.checked_sub(ea)?).ok()?;
            code.get(off..off.checked_add(n)?).map(<[u8]>::to_vec)
        };
        let end = ea + code.len() as u64;
        match site_rules::apply(&role.rule_role(), role.rule.as_deref().unwrap_or(""), vec![(ea, end)], &read) {
            Ok(site) => sites.push(site),
            Err(e) => {
                return err(format!(
                    "{}: {} in {symbol} ({ea:#x}..{end:#x}); candidates: {}",
                    role.name,
                    e.why,
                    candidates(&e.candidates)
                ))
            }
        }
    }
    let first = (sites[0].register, sites[0].value);
    if sites.iter().any(|s| (s.register, s.value) != first) {
        let shown: Vec<String> = sites.iter().map(|s| format!("{:#x} {}", s.real, s.operands())).collect();
        return err(format!(
            "{}: the {} functions named {symbol} ask for different answers: {}",
            role.name,
            sites.len(),
            shown.join(", ")
        ));
    }
    Ok(sites)
}

#[cfg(test)]
mod tests;
