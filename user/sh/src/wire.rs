//! A compact byte form of the syntax tree and the shell state.
//!
//! Ferrite has no `fork`, so a subshell is a new `sh` that is handed
//! everything it needs in this form. Both sides are the same program, so
//! there is no versioning. Reading is still bounds checked.

use alloc::collections::{BTreeMap, BTreeSet};
use core::cell::OnceCell;
use fe_ulib::prelude::*;

use crate::ast::*;

/// Deepest nesting that is read back. The parser allows less.
const MAX_DEPTH: u32 = 2000;

/// The bytes being read.
pub struct Reader<'a> {
    data: &'a [u8],
    depth: u32,
}

impl<'a> Reader<'a> {
    /// Read from `data`.
    pub fn new(data: &'a [u8]) -> Reader<'a> {
        Reader { data, depth: 0 }
    }

    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.data.split_at_checked(n)?;
        self.data = tail;
        Some(head)
    }

    fn length(&mut self) -> Option<usize> {
        let n = u32::get(self)? as usize;
        // Every element takes at least one byte.
        (n <= self.data.len()).then_some(n)
    }

    /// True if everything has been read.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

/// A value with a byte form.
pub trait Wire: Sized {
    /// Append the value to `out`.
    fn put(&self, out: &mut Vec<u8>);
    /// Read a value back, `None` if the bytes are not one.
    fn get(r: &mut Reader<'_>) -> Option<Self>;
}

macro_rules! wire_int {
    ($($t:ty),*) => {$(
        impl Wire for $t {
            fn put(&self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            fn get(r: &mut Reader<'_>) -> Option<Self> {
                Some(<$t>::from_le_bytes(r.bytes(size_of::<$t>())?.try_into().ok()?))
            }
        }
    )*};
}
wire_int!(u8, u32, i32, i64, u64);

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        Some(u8::get(r)? != 0)
    }
}

impl Wire for char {
    fn put(&self, out: &mut Vec<u8>) {
        u32::from(*self).put(out);
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        char::from_u32(u32::get(r)?)
    }
}

impl Wire for String {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        out.extend_from_slice(self.as_bytes());
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        let n = r.length()?;
        core::str::from_utf8(r.bytes(n)?).ok().map(String::from)
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        for x in self {
            x.put(out);
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        let n = r.length()?;
        let mut v = Vec::new();
        v.try_reserve(n.min(4096)).ok()?;
        for _ in 0..n {
            v.push(T::get(r)?);
        }
        Some(v)
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            None => out.push(0),
            Some(x) => {
                out.push(1);
                x.put(out);
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        match u8::get(r)? {
            0 => Some(None),
            1 => Some(Some(T::get(r)?)),
            _ => None,
        }
    }
}

impl<T: Wire> Wire for Box<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (**self).put(out);
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        r.depth += 1;
        let value = if r.depth > MAX_DEPTH {
            None
        } else {
            T::get(r).map(Box::new)
        };
        r.depth -= 1;
        value
    }
}

impl<T: Wire> Wire for Rc<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (**self).put(out);
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        r.depth += 1;
        let value = if r.depth > MAX_DEPTH {
            None
        } else {
            T::get(r).map(Rc::new)
        };
        r.depth -= 1;
        value
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

impl<K: Wire + Ord, V: Wire> Wire for BTreeMap<K, V> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        for (k, v) in self {
            k.put(out);
            v.put(out);
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        let n = r.length()?;
        let mut map = BTreeMap::new();
        for _ in 0..n {
            let k = K::get(r)?;
            map.insert(k, V::get(r)?);
        }
        Some(map)
    }
}

impl<K: Wire + Ord> Wire for BTreeSet<K> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        for k in self {
            k.put(out);
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        let n = r.length()?;
        let mut set = BTreeSet::new();
        for _ in 0..n {
            set.insert(K::get(r)?);
        }
        Some(set)
    }
}

impl<T: Wire + Clone> Wire for OnceCell<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.get().cloned().put(out);
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        let cell = OnceCell::new();
        if let Some(v) = Option::<T>::get(r)? {
            let _ = cell.set(v);
        }
        Some(cell)
    }
}

/// Implement [`Wire`] for a struct by listing its fields.
macro_rules! wire_struct {
    ($name:ty { $($field:ident),* }) => {
        impl $crate::wire::Wire for $name {
            fn put(&self, out: &mut fe_ulib::prelude::Vec<u8>) {
                $($crate::wire::Wire::put(&self.$field, out);)*
            }
            fn get(r: &mut $crate::wire::Reader<'_>) -> Option<Self> {
                Some(Self { $($field: $crate::wire::Wire::get(r)?),* })
            }
        }
    };
}
pub(crate) use wire_struct;

/// Implement [`Wire`] for an enum. Each variant has a number and lists its
/// fields, named or not.
macro_rules! wire_enum {
    ($name:ident { $($tag:literal => $variant:ident $({ $($field:ident),* })? $(( $($item:ident),* ))?),* $(,)? }) => {
        impl Wire for $name {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $($name::$variant $({ $($field),* })? $(( $($item),* ))? => {
                        out.push($tag);
                        $($($field.put(out);)*)?
                        $($($item.put(out);)*)?
                    })*
                }
            }
            fn get(r: &mut Reader<'_>) -> Option<Self> {
                Some(match u8::get(r)? {
                    $($tag => {
                        $($(let $field = Wire::get(r)?;)*)?
                        $($(let $item = Wire::get(r)?;)*)?
                        $name::$variant $({ $($field),* })? $(( $($item),* ))?
                    })*
                    _ => return None,
                })
            }
        }
    };
}

wire_struct!(Word { parts });
wire_struct!(Param {
    name,
    index,
    length,
    indirect,
    op
});
wire_struct!(Redirect {
    fd,
    kind,
    target,
    body
});
wire_struct!(Assign {
    name,
    index,
    append,
    value
});
wire_struct!(Simple {
    line,
    assigns,
    args,
    redirects
});
wire_struct!(CaseArm {
    patterns,
    body,
    end
});
wire_struct!(Function { name, body, source });
wire_struct!(Pipeline {
    negate,
    timed,
    commands,
    text
});
wire_struct!(AndOr { first, rest, text });
wire_struct!(Item { list, background });
wire_struct!(Program { items });

wire_enum!(Part {
    0 => Lit(a),
    1 => Quoted(a),
    2 => Double(a),
    3 => Param(a),
    4 => Command(a),
    5 => Arith(a),
});
wire_enum!(Index {
    0 => At,
    1 => Star,
    2 => Expr(a),
});
wire_enum!(ParamOp {
    0 => Plain,
    1 => Default { colon, word },
    2 => Assign { colon, word },
    3 => Error { colon, word },
    4 => Alternate { colon, word },
    5 => Trim { suffix, longest, pattern },
    6 => Replace { all, anchor, pattern, replacement },
    7 => Substring { offset, length },
    8 => Case { upper, all, pattern },
    9 => Transform(a),
    10 => Names,
});
wire_enum!(Anchor {
    0 => None,
    1 => Start,
    2 => End,
});
wire_enum!(RedirKind {
    0 => Read,
    1 => Write,
    2 => Clobber,
    3 => Append,
    4 => ReadWrite,
    5 => DupIn,
    6 => DupOut,
    7 => HereDoc,
    8 => HereString,
    9 => Both,
    10 => BothAppend,
});
wire_enum!(AssignValue {
    0 => Scalar(a),
    1 => Array(a),
});
wire_enum!(Arg {
    0 => Word(a),
    1 => Assign(a),
});
wire_enum!(Cond {
    0 => Word(a),
    1 => Unary(a, b),
    2 => Binary(a, b, c),
    3 => Not(a),
    4 => And(a, b),
    5 => Or(a, b),
});
wire_enum!(CaseEnd {
    0 => Break,
    1 => FallThrough,
    2 => Continue,
});
wire_enum!(Compound {
    0 => Group(a),
    1 => Subshell(a),
    2 => If { branches, otherwise },
    3 => Loop { until, condition, body },
    4 => For { name, words, body },
    5 => ForArith { init, condition, step, body },
    6 => Case { word, arms },
    7 => Cond(a),
    8 => Arith(a),
});

impl Wire for Command {
    fn put(&self, out: &mut Vec<u8>) {
        match self {
            Command::Simple(s) => {
                out.push(0);
                s.put(out);
            }
            Command::Compound {
                line,
                body,
                redirects,
            } => {
                out.push(1);
                line.put(out);
                body.put(out);
                redirects.put(out);
            }
            Command::Function(f) => {
                out.push(2);
                f.put(out);
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Option<Self> {
        Some(match u8::get(r)? {
            0 => Command::Simple(Simple::get(r)?),
            1 => Command::Compound {
                line: u32::get(r)?,
                body: Box::get(r)?,
                redirects: Vec::get(r)?,
            },
            2 => Command::Function(Rc::get(r)?),
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    #[test]
    fn trees_survive_the_round_trip() {
        let source = r#"
a=1 b+=(x [3]=y) export c=$d >out 2>&1 <<<here
f() { local x="${1:-d}" y=${a[@]} ${#z} ${!q} ${p##*/} ${p/a/b} ${p:1:2} ${p^^} ${p@Q}; }
if [[ -n $x && ( a == b* || ! -f z ) ]]; then :; elif (( i++ )); then echo $((1+2)); else (ls) | wc; fi
while read -r l; do case $l in a|b) ;; c) ;& *) echo `date` ;;& esac; done < file &
for i in 1 2 $(seq 3); do ! time echo ${!p*} && true || false; done; for ((i=0;i<3;i++)) do :; done
cat <<END
body $x
END
"#;
        let program = parse(source).unwrap();
        let mut bytes = Vec::new();
        program.put(&mut bytes);
        let mut r = Reader::new(&bytes);
        let back = Program::get(&mut r).unwrap();
        assert!(r.is_empty());
        assert_eq!(back, program);
    }

    #[test]
    fn damaged_bytes_are_refused() {
        let program = parse("for i in a b; do echo ${i:-x} | cat; done").unwrap();
        let mut bytes = Vec::new();
        program.put(&mut bytes);
        for cut in 0..bytes.len() {
            assert!(Program::get(&mut Reader::new(&bytes[..cut])).is_none());
        }
        for at in 0..bytes.len() {
            let mut broken = bytes.clone();
            broken[at] ^= 0xFF;
            // Any answer is fine as long as there is one.
            let _ = Program::get(&mut Reader::new(&broken));
        }
    }
}
