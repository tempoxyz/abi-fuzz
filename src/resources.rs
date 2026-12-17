//! Each relation maps typed keys to state and preserves insertion order for seeded sampling.

use rand::{Rng, RngCore};

/// Declare typed tables and their resource kinds in seeded sampling order.
/// Each entry maps a kind to a field, e.g. `Balance => balances: Table<Account, u64>`.
#[macro_export]
macro_rules! resource_schema {
    (
        $kind_vis:vis enum $kind:ident;
        $vis:vis struct $tables:ident {
            $($variant:ident => $field:ident: $table:ty),+ $(,)?
        }
    ) => {
        /// A resource kind indexed by declaration order.
        #[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
        $kind_vis enum $kind { $($variant),+ }

        impl $kind {
            /// All resource kinds in sampling order.
            $kind_vis const ALL: &'static [Self] = &[$(Self::$variant),+];
        }

        impl From<$kind> for usize {
            fn from(kind: $kind) -> Self { kind as usize }
        }

        #[derive(Clone, Debug, Default)]
        $vis struct $tables { $($vis $field: $table),+ }

        impl $tables {
            /// Kinds with at least one row defined or modified by this input.
            $vis fn changed(&self) -> impl Iterator<Item = $kind> + Clone {
                [$(self.$field.has_created().then_some($kind::$variant)),+].into_iter().flatten()
            }
        }
    };
}

/// Calls that produce or consume each resource kind, in registration order.
/// Use a call identifier that distinguishes functions with identical selectors.
#[derive(Debug)]
pub struct Index<K, C> {
    producer_kinds: Vec<K>,
    producers: Vec<Vec<C>>,
    consumers: Vec<Vec<C>>,
}

impl<K: Copy + Into<usize>, C: Copy> Index<K, C> {
    /// Register (call, output, inputs) triples. Repeated inputs count once per call.
    /// Kinds must be dense indices in declaration order, as in [`crate::resource_schema!`].
    pub fn new<D: IntoIterator<Item = K>>(
        kinds: &[K],
        calls: impl IntoIterator<Item = (C, Option<K>, D)>,
    ) -> Self {
        let mut producers = vec![Vec::new(); kinds.len()];
        let mut consumers = vec![Vec::new(); kinds.len()];
        let mut last = vec![None; kinds.len()];
        for (i, (call, output, inputs)) in calls.into_iter().enumerate() {
            if let Some(kind) = output {
                producers[kind.into()].push(call);
            }
            for kind in inputs {
                let slot = kind.into();
                if last[slot] != Some(i) {
                    consumers[slot].push(call);
                    last[slot] = Some(i);
                }
            }
        }
        let producer_kinds = kinds
            .iter()
            .copied()
            .filter(|kind| !producers[(*kind).into()].is_empty())
            .collect();
        Self {
            producer_kinds,
            producers,
            consumers,
        }
    }

    /// Kinds with at least one producer, in declaration order.
    pub fn producer_kinds(&self) -> &[K] {
        &self.producer_kinds
    }

    /// Calls that can create this kind.
    pub fn producers(&self, kind: K) -> &[C] {
        &self.producers[kind.into()]
    }

    /// Calls that accept this kind as an input.
    pub fn consumers(&self, kind: K) -> &[C] {
        &self.consumers[kind.into()]
    }
}

/// The identity and current state of a resource.
#[derive(Clone, Debug)]
pub struct Row<K, S> {
    /// Unique within this table.
    pub key: K,
    /// Replaced on a write to the same key.
    pub state: S,
    /// Defined or modified by this input, rather than untouched from the initial world.
    pub created: bool,
}

impl<K, S> Row<K, S> {
    /// Mark this row as written by this input and return its state.
    pub fn touch(&mut self) -> &mut S {
        self.created = true;
        &mut self.state
    }
}

/// A single relation. Empty tables don't allocate. No boxed values or type casts.
#[derive(Clone, Debug)]
pub struct Table<K, S>(Vec<Row<K, S>>);

impl<K, S> Table<K, S> {
    /// An empty relation that can be borrowed without allocation.
    pub const EMPTY: Self = Self(Vec::new());
}

impl<K, S> Default for Table<K, S> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<K: Eq, S> Table<K, S> {
    /// Insert or replace a row. A write supersedes any earlier definition.
    pub fn put(&mut self, key: K, state: S, created: bool) {
        if let Some(row) = self.0.iter_mut().find(|row| row.key == key) {
            row.state = state;
            row.created = created;
        } else {
            self.0.push(Row {
                key,
                state,
                created,
            });
        }
    }

    /// Record a definition made by the current input.
    pub fn define(&mut self, key: K, state: S) {
        self.put(key, state, true);
    }

    /// Look up the state for this exact key.
    pub fn get(&self, key: K) -> Option<&S> {
        self.0.iter().find(|row| row.key == key).map(|r| &r.state)
    }

    /// Look up the mutable row for this exact key.
    pub fn row_mut(&mut self, key: K) -> Option<&mut Row<K, S>> {
        self.0.iter_mut().find(|row| row.key == key)
    }

    /// Change a value without changing its identity or origin.
    pub fn get_mut(&mut self, key: K) -> Option<&mut S> {
        self.row_mut(key).map(|r| &mut r.state)
    }

    /// Mark an existing row as written by this input and return its state.
    pub fn touch(&mut self, key: K) -> Option<&mut S> {
        self.row_mut(key).map(Row::touch)
    }

    /// All rows, in first-definition order.
    pub fn rows(&self) -> impl ExactSizeIterator<Item = &Row<K, S>> + DoubleEndedIterator + Clone {
        self.0.iter()
    }

    /// All states, for transitions that affect the entire table.
    pub fn rows_mut(&mut self) -> impl Iterator<Item = &mut S> {
        self.0.iter_mut().map(|r| &mut r.state)
    }

    /// Whether any current row was defined or modified by this input.
    pub fn has_created(&self) -> bool {
        self.0.iter().any(|row| row.created)
    }

    /// Prefer a row written by this input over a fixture row.
    pub fn pick_any(&self, rng: &mut dyn RngCore) -> Option<&Row<K, S>> {
        self.pick(rng, true, |_| true)
    }

    /// Uniformly sample matching rows without allocating a candidate list. When
    /// requested, prefer input definitions but fall back to matching initial rows.
    pub fn pick(
        &self,
        rng: &mut dyn RngCore,
        prefer_created: bool,
        fits: impl Fn(&Row<K, S>) -> bool,
    ) -> Option<&Row<K, S>> {
        let matches = self.0.iter().filter(|row| fits(row));
        if prefer_created {
            let created = matches.clone().filter(|row| row.created);
            if let Some(row) = choose(created, rng) {
                return Some(row);
            }
        }
        choose(matches, rng)
    }
}

/// Sample uniformly, returning `None` without drawing if the iterator is empty.
pub fn choose<T>(mut items: impl Iterator<Item = T> + Clone, rng: &mut dyn RngCore) -> Option<T> {
    let len = items.clone().count();
    if len == 0 {
        return None;
    }
    items.nth(rng.random_range(0..len))
}
