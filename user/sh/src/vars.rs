//! Shell variables, arrays, attributes and the scopes of `local`.

use alloc::collections::BTreeMap;
use fe_ulib::prelude::*;

use crate::wire::{Reader, Wire, wire_struct};

/// Largest index of an array.
pub const MAX_INDEX: i64 = i32::MAX as i64;

/// What a variable holds.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Value {
    /// Declared but without a value.
    #[default]
    Unset,
    /// A string.
    Scalar(String),
    /// An indexed array, which may have gaps.
    Array(BTreeMap<i64, String>),
}

impl Wire for Value {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            Value::Unset => out.push(0),
            Value::Scalar(s) => {
                out.push(1);
                s.put(out);
            }
            Value::Array(a) => {
                out.push(2);
                a.put(out);
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        Some(match u8::get(r)? {
            0 => Value::Unset,
            1 => Value::Scalar(String::get(r)?),
            2 => Value::Array(BTreeMap::get(r)?),
            _ => return None,
        })
    }
}

/// A variable and its attributes.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Var {
    /// The value.
    pub value: Value,
    /// Passed to programs.
    pub exported: bool,
    /// Cannot be changed or unset.
    pub readonly: bool,
}

wire_struct!(Var {
    value,
    exported,
    readonly
});

impl Var {
    /// The value as `$name` shows it: arrays give element 0.
    pub fn scalar(&self) -> Option<&str> {
        match &self.value {
            Value::Unset => None,
            Value::Scalar(s) => Some(s),
            Value::Array(a) => a.get(&0).map(String::as_str),
        }
    }

    /// All elements.
    pub fn elements(&self) -> Vec<String> {
        match &self.value {
            Value::Unset => Vec::new(),
            Value::Scalar(s) => vec![s.clone()],
            Value::Array(a) => a.values().cloned().collect(),
        }
    }

    /// All indices.
    pub fn keys(&self) -> Vec<i64> {
        match &self.value {
            Value::Unset => Vec::new(),
            Value::Scalar(_) => vec![0],
            Value::Array(a) => a.keys().copied().collect(),
        }
    }
}

/// All variables of the shell.
#[derive(Debug, Default)]
pub struct Vars {
    map: BTreeMap<String, Var>,
    /// For each active function, what its `local` names held before.
    scopes: Vec<BTreeMap<String, Option<Var>>>,
}

/// The message for a change to a read-only variable.
pub fn readonly_message(name: &str) -> String {
    format!("{name}: readonly variable")
}

impl Vars {
    /// Look a variable up.
    pub fn get(&self, name: &str) -> Option<&Var> {
        self.map.get(name)
    }

    /// The text of `$name`.
    pub fn value(&self, name: &str) -> Option<&str> {
        self.map.get(name).and_then(Var::scalar)
    }

    /// All names in order.
    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.map.keys()
    }

    /// All variables in order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Var)> {
        self.map.iter()
    }

    fn writable(&mut self, name: &str) -> Result<&mut Var, String> {
        let var = self.map.entry(name.into()).or_default();
        if var.readonly {
            return Err(readonly_message(name));
        }
        Ok(var)
    }

    /// Set the value of a variable. An array gets it as element 0.
    pub fn set(&mut self, name: &str, value: String) -> Result<(), String> {
        let var = self.writable(name)?;
        match &mut var.value {
            Value::Array(a) => {
                a.insert(0, value);
            }
            v => *v = Value::Scalar(value),
        }
        Ok(())
    }

    /// Append to the value, for `+=`.
    pub fn append(&mut self, name: &str, text: &str) -> Result<(), String> {
        let var = self.writable(name)?;
        match &mut var.value {
            Value::Unset => var.value = Value::Scalar(text.into()),
            Value::Scalar(s) => s.push_str(text),
            Value::Array(a) => a.entry(0).or_default().push_str(text),
        }
        Ok(())
    }

    /// Replace the whole value with an array.
    pub fn set_array(&mut self, name: &str, array: BTreeMap<i64, String>) -> Result<(), String> {
        self.writable(name)?.value = Value::Array(array);
        Ok(())
    }

    /// The position `index` stands for. Negative ones count from the end.
    pub fn resolve_index(&self, name: &str, index: i64) -> Result<i64, String> {
        let at = if index < 0 {
            let last = match self.map.get(name).map(|v| &v.value) {
                Some(Value::Array(a)) => a.keys().next_back().copied(),
                Some(Value::Scalar(_)) => Some(0),
                _ => None,
            };
            last.map_or(-1, |l| l + 1 + index)
        } else {
            index
        };
        if (0..=MAX_INDEX).contains(&at) {
            Ok(at)
        } else {
            Err(format!("{name}: bad array subscript"))
        }
    }

    /// Element `index` of a variable.
    pub fn element(&self, name: &str, index: i64) -> Option<&str> {
        let at = self.resolve_index(name, index).ok()?;
        match &self.map.get(name)?.value {
            Value::Unset => None,
            Value::Scalar(s) => (at == 0).then_some(s.as_str()),
            Value::Array(a) => a.get(&at).map(String::as_str),
        }
    }

    /// Set one element, turning a plain variable into an array.
    pub fn set_element(&mut self, name: &str, index: i64, value: String) -> Result<(), String> {
        let at = self.resolve_index(name, index)?;
        let var = self.writable(name)?;
        match &mut var.value {
            Value::Array(a) => {
                a.insert(at, value);
            }
            old => {
                let mut a = BTreeMap::new();
                if let Value::Scalar(s) = old {
                    a.insert(0, core::mem::take(s));
                }
                a.insert(at, value);
                *old = Value::Array(a);
            }
        }
        Ok(())
    }

    /// Remove one element.
    pub fn unset_element(&mut self, name: &str, index: i64) -> Result<(), String> {
        if !self.map.contains_key(name) {
            return Ok(());
        }
        let at = self.resolve_index(name, index)?;
        let var = self.writable(name)?;
        match &mut var.value {
            Value::Array(a) => {
                a.remove(&at);
            }
            Value::Scalar(_) if at == 0 => var.value = Value::Unset,
            _ => {}
        }
        Ok(())
    }

    /// Remove a variable.
    pub fn unset(&mut self, name: &str) -> Result<(), String> {
        if self.map.get(name).is_some_and(|v| v.readonly) {
            return Err(readonly_message(name));
        }
        // A local variable stays local, it just has no value.
        if self.scopes.last().is_some_and(|s| s.contains_key(name)) {
            self.map.insert(name.into(), Var::default());
        } else {
            self.map.remove(name);
        }
        Ok(())
    }

    /// Mark a variable as exported or not.
    pub fn set_exported(&mut self, name: &str, exported: bool) {
        self.map.entry(name.into()).or_default().exported = exported;
    }

    /// Mark a variable as read-only.
    pub fn set_readonly(&mut self, name: &str) {
        self.map.entry(name.into()).or_default().readonly = true;
    }

    /// Enter a function.
    pub fn push_scope(&mut self) {
        self.scopes.push(BTreeMap::new());
    }

    /// Leave a function and put back what its locals covered.
    pub fn pop_scope(&mut self) {
        for (name, old) in self.scopes.pop().unwrap_or_default() {
            match old {
                Some(var) => self.map.insert(name, var),
                None => self.map.remove(&name),
            };
        }
    }

    /// Make `name` local to the current function. It starts unset but keeps
    /// the export attribute.
    pub fn make_local(&mut self, name: &str) -> Result<(), String> {
        let old = self.map.get(name).cloned();
        if old.as_ref().is_some_and(|v| v.readonly) {
            return Err(readonly_message(name));
        }
        let Some(scope) = self.scopes.last_mut() else {
            return Err("can only be used in a function".into());
        };
        if !scope.contains_key(name) {
            let exported = old.as_ref().is_some_and(|v| v.exported);
            scope.insert(name.into(), old);
            self.map.insert(
                name.into(),
                Var {
                    value: Value::Unset,
                    exported,
                    readonly: false,
                },
            );
        }
        Ok(())
    }

    /// The exported variables that have a value.
    pub fn environment(&self) -> Vec<(String, String)> {
        self.map
            .iter()
            .filter(|(_, v)| v.exported)
            .filter_map(|(k, v)| Some((k.clone(), v.scalar()?.into())))
            .collect()
    }

    /// Append all variables to `out`, for a subshell.
    pub fn save(&self, out: &mut Vec<u8>) {
        self.map.put(out);
    }

    /// Replace all variables with saved ones.
    pub fn restore(&mut self, r: &mut Reader<'_>) -> Option<()> {
        self.map = BTreeMap::get(r)?;
        self.scopes.clear();
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locals_hide_and_come_back() {
        let mut v = Vars::default();
        v.set("x", "outer".into()).unwrap();
        v.push_scope();
        v.make_local("x").unwrap();
        v.make_local("y").unwrap();
        assert_eq!(v.value("x"), None);
        v.set("x", "inner".into()).unwrap();
        v.unset("x").unwrap();
        v.set("x", "again".into()).unwrap();
        v.pop_scope();
        assert_eq!(v.value("x"), Some("outer"));
        assert!(v.get("y").is_none());
    }

    #[test]
    fn arrays_and_negative_indices() {
        let mut v = Vars::default();
        v.set("a", "zero".into()).unwrap();
        v.set_element("a", 5, "five".into()).unwrap();
        assert_eq!(v.element("a", -1), Some("five"));
        assert_eq!(v.element("a", 0), Some("zero"));
        assert_eq!(v.element("a", 3), None);
        v.unset_element("a", -1).unwrap();
        assert_eq!(v.get("a").unwrap().keys(), [0]);
        assert!(v.set_element("a", -9, "x".into()).is_err());
        v.set_readonly("a");
        assert!(v.set("a", "no".into()).is_err());
        assert!(v.unset("a").is_err());
    }
}
