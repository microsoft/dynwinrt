// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use std::{
  cell::RefCell,
  ops::Deref,
  rc::{Rc, Weak},
  sync::Arc,
};

pub(crate) trait ApartmentOwner {
  fn check(&self) -> napi::Result<()> {
    Ok(())
  }
  fn disconnect(&self) -> napi::Result<()> {
    Ok(())
  }
  fn release(&self) -> napi::Result<()> {
    Ok(())
  }
}

// The pending registration, not the completion callback, owns this token.
// Dropping it before invoking JS allows a continuation to leave immediately.
pub(crate) struct PendingDelivery(&'static str);

impl PendingDelivery {
  pub(crate) fn start(label: &'static str) -> Option<Arc<Self>> {
    crate::initialization::managed_apartment_active().then(|| {
      let token = Arc::new(Self(label));
      register_shared(&token);
      token
    })
  }
}

impl ApartmentOwner for PendingDelivery {
  fn check(&self) -> napi::Result<()> {
    Err(napi::Error::from_reason(format!(
      "Cannot leave the WinRT apartment while {} is pending; await delivery and retry",
      self.0
    )))
  }
}

pub(crate) fn owns_references(typ: &dynwinrt::TypeHandle) -> bool {
  typ.kind().needs_drop()
    || (matches!(typ.kind(), dynwinrt::TypeKind::Struct(_))
      && (0..typ.field_count()).any(|index| owns_references(&typ.field_type(index))))
}

// Mutable reference-bearing structs need stable storage even before entry.
pub(crate) enum Storage<T> {
  Inline(T),
  Tracked(Rc<T>),
}

impl<T: ApartmentOwner + 'static> Storage<T> {
  pub(crate) fn container(value: T, typ: &dynwinrt::TypeHandle) -> Self {
    if crate::initialization::managed_apartment_active() && owns_references(typ) {
      Self::new(value)
    } else {
      Self::Inline(value)
    }
  }

  pub(crate) fn new(value: T) -> Self {
    if !crate::initialization::managed_apartment_active() {
      return Self::Inline(value);
    }
    let owner = Rc::new(value);
    insert(&owner);
    Self::Tracked(owner)
  }
}

impl<T> Deref for Storage<T> {
  type Target = T;
  fn deref(&self) -> &T {
    match self {
      Self::Inline(value) => value,
      Self::Tracked(owner) => owner,
    }
  }
}

// Native callback holders can outlive the JS wrapper on another thread.
// Keep their Arc slots in the same registration order as JS-local owners.
enum Owner<L, S> {
  Local(L),
  Shared(S),
}

type WeakOwner = Owner<Weak<dyn ApartmentOwner>, std::sync::Weak<dyn ApartmentOwner>>;
type LiveOwner = Owner<Rc<dyn ApartmentOwner>, Arc<dyn ApartmentOwner>>;

impl WeakOwner {
  fn alive(&self) -> bool {
    match self {
      Self::Local(owner) => owner.strong_count() != 0,
      Self::Shared(owner) => owner.strong_count() != 0,
    }
  }
  fn upgrade(&self) -> Option<LiveOwner> {
    match self {
      Self::Local(owner) => owner.upgrade().map(Owner::Local),
      Self::Shared(owner) => owner.upgrade().map(Owner::Shared),
    }
  }
}

impl Deref for LiveOwner {
  type Target = dyn ApartmentOwner;
  fn deref(&self) -> &Self::Target {
    match self {
      Self::Local(owner) => owner.as_ref(),
      Self::Shared(owner) => owner.as_ref(),
    }
  }
}

#[derive(Default)]
struct Registry {
  entries: Vec<WeakOwner>,
  next_compaction: usize,
}

thread_local! {
  static OWNERS: RefCell<Registry> = RefCell::default();
}

pub(crate) fn live_count() -> usize {
  OWNERS.with_borrow(|registry| {
    registry
      .entries
      .iter()
      .filter(|owner| owner.alive())
      .count()
  })
}

pub(crate) fn register<T: ApartmentOwner + 'static>(owner: &Rc<T>) {
  if !crate::initialization::managed_apartment_active() {
    return;
  }
  insert(owner);
}

fn insert<T: ApartmentOwner + 'static>(owner: &Rc<T>) {
  push(Owner::Local(
    Rc::downgrade(owner) as Weak<dyn ApartmentOwner>
  ));
}

// Only the creating thread upgrades the weak entry. Arc-backed raw COM
// references are not Send, unlike cross-thread callback controls.
pub(crate) fn register_shared<T: ApartmentOwner + 'static>(owner: &Arc<T>) {
  if crate::initialization::managed_apartment_active() {
    push(Owner::Shared(
      Arc::downgrade(owner) as std::sync::Weak<dyn ApartmentOwner>
    ));
  }
}

fn push(entry: WeakOwner) {
  OWNERS.with_borrow_mut(|registry| {
    if registry.entries.len() >= registry.next_compaction {
      registry.entries.retain(WeakOwner::alive);
      registry.next_compaction = (registry.entries.len() * 2).max(256);
    }

    registry.entries.push(entry);
  });
}

fn snapshot() -> Vec<LiveOwner> {
  OWNERS.with_borrow(|registry| {
    registry
      .entries
      .iter()
      .rev()
      .filter_map(WeakOwner::upgrade)
      .collect()
  })
}

pub(crate) fn drain(operation: &str) -> napi::Result<()> {
  for _ in 0..1024 {
    // No TLS borrow across COM calls. Keep the weak entries until the entire
    // batch succeeds, including on a retry after a fallible disconnect.
    let owners = snapshot();
    for owner in &owners {
      owner.check()?;
    }
    crate::initialization::check_cancelled_operations(operation)?;
    let cleared = crate::activation_factory::clear();
    if owners.is_empty() && !cleared && OWNERS.with_borrow(|r| r.entries.is_empty()) {
      return Ok(());
    }
    for owner in &owners {
      owner.disconnect()?;
    }
    for owner in &owners {
      owner.release()?;
    }
    // The snapshot keeps its entire prefix alive even if reentrant
    // registrations compact dead slots. Leave newer entries for the next pass.
    OWNERS.with_borrow_mut(|registry| {
      registry.entries.retain(WeakOwner::alive);
      registry.entries.drain(..owners.len());
      if registry.entries.is_empty() {
        *registry = Registry::default();
      }
    });
  }
  Err(napi::Error::from_reason(
    "WinRT apartment cleanup did not settle; retry on the owner thread",
  ))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::cell::Cell;

  struct Probe {
    id: u32,
    log: Rc<RefCell<Vec<u32>>>,
    blocked: Cell<bool>,
    next: Option<Rc<Probe>>,
  }

  impl ApartmentOwner for Probe {
    fn check(&self) -> napi::Result<()> {
      if self.blocked.get() {
        return Err(napi::Error::from_reason("borrowed"));
      }
      Ok(())
    }
    fn release(&self) -> napi::Result<()> {
      self.log.borrow_mut().push(self.id);
      if let Some(next) = &self.next {
        insert(next);
      }
      Ok(())
    }
  }

  #[test]
  fn preflight_is_atomic_and_reentrant_additions_drain_after_the_lifo_batch() {
    let log = Rc::new(RefCell::new(Vec::new()));
    let probe = |id, next| {
      Rc::new(Probe {
        id,
        log: log.clone(),
        blocked: Cell::new(false),
        next,
      })
    };
    let first = probe(1, None);
    let last = probe(2, Some(probe(3, None)));
    first.blocked.set(true);
    insert(&first);
    insert(&last);
    assert!(drain("test").is_err());
    assert!(log.borrow().is_empty());
    first.blocked.set(false);
    drain("test").unwrap();
    assert_eq!(*log.borrow(), [2, 1, 3]);
  }

  #[test]
  fn short_lived_owners_do_not_pin_or_accumulate() {
    for _ in 0..10_000 {
      insert(&Rc::new(RefCell::new(dynwinrt::WinRTValue::Null)));
    }
    assert!(snapshot().is_empty());
    assert!(OWNERS.with_borrow(|r| r.entries.len()) <= 256);
    drain("test").unwrap();
  }
}
