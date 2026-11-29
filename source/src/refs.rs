use {
    crate::{
        node::NodeId,
        value::{
            Field,
            Json,
            Path,
            Reference,
            Target,
        },
    },
    std::{
        collections::{
            BTreeMap,
            BTreeSet,
            HashMap,
            HashSet,
        },
        fmt,
        marker::PhantomData,
    },
};

macro_rules! collection_ref{
    ($wrapper: ident, $value: ty, $($coll: ty), *) => {
        impl < T > Clone for $wrapper < T > {
            fn clone(&self) -> Self {
                return $wrapper {
                    base: self.base.clone(),
                    _t: PhantomData,
                };
            }
        }
        impl < T > fmt:: Debug for $wrapper < T > {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                return f.debug_tuple(stringify!($wrapper)).field(&self.base).finish();
            }
        }
        impl < T > PartialEq for $wrapper < T > {
            fn eq(&self, other: &Self) -> bool {
                return self.base == other.base;
            }
        }
        impl < T > Refs for $wrapper < T > {
            type Value = $value;
            fn base(&self) -> &RefBase {
                return &self.base;
            }
            fn from_base(base: RefBase) -> Self {
                return $wrapper {
                    base: base,
                    _t: PhantomData,
                };
            }
        }
        $(impl < T: Referable > Referable for $coll {
            type Ref = $wrapper < T >;
            type OptionRef = $wrapper < T >;
            fn reference(base: RefBase) -> $wrapper < T > {
                return $wrapper:: from_base(base);
            }
            fn option_reference(base: RefBase) -> $wrapper < T > {
                return $wrapper:: from_base(base);
            }
        }) *
    };
}

macro_rules! leaf_referable{
    ($($t: ty), *) => {
        $(impl Referable for $t {
            type Ref = Field <$t >;
            type OptionRef = Field < Option <$t >>;
            fn reference(base: RefBase) -> Field <$t > {
                return base.to_field();
            }
            fn option_reference(base: RefBase) -> Field < Option <$t >> {
                return base.to_field();
            }
        }) *
    };
}

macro_rules! tuple_referable{
    ($(($($t: ident), +)), *) => {
        $(impl < $($t), + > Referable for($($t,) +) {
            type Ref = Field <($($t,) +) >;
            type OptionRef = Field < Option <($($t,) +) >>;
            fn reference(base: RefBase) -> Self::Ref {
                return base.to_field();
            }
            fn option_reference(base: RefBase) -> Self::OptionRef {
                return base.to_field();
            }
        }) *
    };
}

collection_ref!(ListRef, Vec < T >, Vec < T >, BTreeSet < T >, HashSet < T >);

collection_ref!(MapRef, BTreeMap < String, T >, BTreeMap < String, T >, HashMap < String, T >);

leaf_referable!((), String, bool, i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, Json);

tuple_referable!(
    (A),
    (A, B),
    (A, B, C),
    (A, B, C, D),
    (A, B, C, D, E),
    (A, B, C, D, E, F),
    (A, B, C, D, E, F, G),
    (A, B, C, D, E, F, G, H)
);

pub trait Referable {
    type OptionRef;
    type Ref;

    fn option_reference(base: RefBase) -> Self::OptionRef;
    fn reference(base: RefBase) -> Self::Ref;
}

impl<T: Referable> Referable for Box<T> {
    type OptionRef = T::OptionRef;
    type Ref = T::Ref;

    fn option_reference(base: RefBase) -> T::OptionRef {
        return T::option_reference(base);
    }

    fn reference(base: RefBase) -> T::Ref {
        return T::reference(base);
    }
}

impl<T: Referable> Referable for Option<T> {
    type OptionRef = T::OptionRef;
    type Ref = T::OptionRef;

    fn option_reference(base: RefBase) -> T::OptionRef {
        return T::option_reference(base);
    }

    fn reference(base: RefBase) -> T::OptionRef {
        return T::option_reference(base);
    }
}

pub trait Refs: Sized {
    type Value;

    fn all(&self) -> Field<Self::Value> {
        return self.base().clone().to_field();
    }

    fn at<T>(&self, path: impl Into<Path>) -> Field<T> {
        let mut base = self.base().clone();
        for seg in path.into().0 {
            base.path = base.path.join(seg);
        }
        return base.to_field();
    }
    fn base(&self) -> &RefBase;
    fn from_base(base: RefBase) -> Self;

    fn generation(&self) -> Field<u64> {
        return Field::reference(Reference {
            node: self.base().node.clone(),
            target: Target::Generation,
            weak: self.base().weak,
        });
    }

    fn node(&self) -> &NodeId {
        return &self.base().node;
    }

    fn of(node: impl Into<NodeId>) -> Self {
        return Self::from_base(RefBase {
            node: node.into(),
            path: Path::root(),
            weak: false,
        });
    }

    fn weak(self) -> Self {
        return Self::from_base(RefBase {
            weak: true,
            ..self.base().clone()
        });
    }
}

pub struct ListRef<T> {
    _t: PhantomData<fn() -> T>,
    base: RefBase,
}

impl<T: Referable> ListRef<T> {
    pub fn get(&self, i: usize) -> T::Ref {
        return T::reference(self.base.index(i));
    }
}

pub struct MapRef<T> {
    _t: PhantomData<fn() -> T>,
    base: RefBase,
}

impl<T: Referable> MapRef<T> {
    pub fn get(&self, key: &str) -> T::Ref {
        return T::reference(self.base.key(key));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefBase {
    pub node: NodeId,
    pub path: Path,
    pub weak: bool,
}

impl RefBase {
    pub fn field<T: Referable>(&self, key: &str) -> T::Ref {
        return T::reference(self.key(key));
    }

    pub fn index(&self, i: usize) -> RefBase {
        return RefBase {
            node: self.node.clone(),
            path: self.path.clone().index(i),
            weak: self.weak,
        };
    }

    pub fn key(&self, k: &str) -> RefBase {
        return RefBase {
            node: self.node.clone(),
            path: self.path.clone().key(k),
            weak: self.weak,
        };
    }

    pub fn to_field<T>(self) -> Field<T> {
        return Field::reference(Reference {
            node: self.node,
            target: Target::Output(self.path),
            weak: self.weak,
        });
    }
}
