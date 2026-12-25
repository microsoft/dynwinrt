// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

use crate::DynWinRTValue;
use dynwinrt::WinRTValue;
use napi::Env;
use std::{
  cell::RefCell,
  collections::{HashMap, HashSet, VecDeque},
  rc::Rc,
};
use windows::{
  core::{GUID, HSTRING},
  Win32::System::Com::CoGetApartmentType,
};

const CAPACITY: usize = 256;
pub(crate) type Key = (String, Option<GUID>);

#[derive(Default)]
struct Cache {
  apartment: Option<(i32, i32)>,
  entries: HashMap<Key, Rc<DynWinRTValue>>,
  fifo: VecDeque<Key>,
}

thread_local! {
  static CACHE: RefCell<Cache> = RefCell::default();
  static REGISTERED_ENVS: RefCell<HashSet<usize>> = RefCell::default();
}

pub(crate) fn cached_count() -> usize {
  CACHE.with_borrow(|cache| cache.entries.len())
}

pub(crate) fn clear() -> bool {
  // Release may reenter the binding. Never hold a TLS borrow across COM calls.
  let cache = CACHE.with(RefCell::take);
  !cache.entries.is_empty()
}

pub(crate) fn get(env: Env, class_name: String, iid: Option<GUID>) -> napi::Result<WinRTValue> {
  borrow_cached(env, &(class_name, iid))?.clone_checked_winrt_value()
}

// This native carrier is never exposed to JS. Pin it independently of the TLS
// map so a reentrant shutdown can evict it while dispatch is still in flight.
pub(crate) fn borrow_cached(env: Env, key: &Key) -> napi::Result<Rc<DynWinRTValue>> {
  let (class_name, iid) = key;
  let env_key = env.raw() as usize;
  if !REGISTERED_ENVS.with(|envs| envs.borrow().contains(&env_key)) {
    let _hook = env.add_env_cleanup_hook(env_key, |key| {
      REGISTERED_ENVS.with(|envs| envs.borrow_mut().remove(&key));
      clear();
    })?;
    REGISTERED_ENVS.with(|envs| envs.borrow_mut().insert(env_key));
  }

  dynwinrt::ensure_winrt_apartment().map_err(|e| {
    crate::winrt_error::throw_dynwinrt_context(env, e, &format!("ActivationFactory '{class_name}'"))
  })?;
  let (mut kind, mut qualifier) = Default::default();
  unsafe { CoGetApartmentType(&mut kind, &mut qualifier) }
    .map_err(|e| crate::winrt_error::throw_windows(env, e))?;
  let apartment = Some((kind.0, qualifier.0));
  let stale = CACHE.with(|cache| {
    let mut cache = cache.borrow_mut();
    if cache.apartment == apartment {
      return None;
    }
    cache.fifo.clear();
    cache.apartment = apartment;
    Some(std::mem::take(&mut cache.entries))
  });
  drop(stale);
  if let Some(hit) = CACHE.with(|cache| cache.borrow().entries.get(key).cloned()) {
    return Ok(hit);
  }

  let factory =
    dynwinrt::ro_get_activation_factory_2(&HSTRING::from(key.0.as_str())).map_err(|e| {
      crate::winrt_error::throw_dynwinrt_context(env, e, &format!("ActivationFactory '{}'", key.0))
    })?;
  let value = if let Some(iid) = iid {
    let result = factory.cast(iid);
    drop(factory);
    result
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "QueryInterface failed"))?
  } else {
    factory
  };
  let owned = Rc::new(DynWinRTValue::new(value));
  let evicted = CACHE.with(|cache| {
    let mut cache = cache.borrow_mut();
    // Activation may itself have reentered the binding.
    if cache.apartment != apartment || cache.entries.contains_key(key) {
      return None;
    }
    cache.fifo.push_back(key.clone());
    cache.entries.insert(key.clone(), Rc::clone(&owned));
    if cache.entries.len() > CAPACITY {
      let oldest = cache.fifo.pop_front()?;
      return cache.entries.remove(&oldest);
    }
    None
  });
  drop(evicted);
  Ok(owned)
}
