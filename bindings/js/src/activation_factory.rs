// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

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
type Key = (String, Option<GUID>);

#[derive(Default)]
struct Cache {
  apartment: Option<(i32, i32)>,
  entries: HashMap<Key, Rc<WinRTValue>>,
  fifo: VecDeque<Key>,
}

thread_local! {
  static CACHE: RefCell<Cache> = RefCell::default();
  static REGISTERED_ENVS: RefCell<HashSet<usize>> = RefCell::default();
}

pub(crate) fn clear() -> bool {
  // Release may reenter the binding. Never hold a TLS borrow across COM calls.
  let cache = CACHE.with(RefCell::take);
  !cache.entries.is_empty()
}

pub(crate) fn get(env: Env, class_name: String, iid: Option<GUID>) -> napi::Result<WinRTValue> {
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
  let key = (class_name, iid);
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
  if let Some(hit) = CACHE.with(|cache| cache.borrow().entries.get(&key).cloned()) {
    return Ok((*hit).clone());
  }

  let factory =
    dynwinrt::ro_get_activation_factory_2(&HSTRING::from(key.0.as_str())).map_err(|e| {
      crate::winrt_error::throw_dynwinrt_context(env, e, &format!("ActivationFactory '{}'", key.0))
    })?;
  let value = if let Some(iid) = iid {
    let result = factory.cast(&iid);
    drop(factory);
    result
      .map_err(|e| crate::winrt_error::throw_dynwinrt_context(env, e, "QueryInterface failed"))?
  } else {
    factory
  };
  let owned = Rc::new(value.clone());
  let evicted = CACHE.with(|cache| {
    let mut cache = cache.borrow_mut();
    // Activation and AddRef may themselves have reentered the binding.
    if cache.apartment != apartment || cache.entries.contains_key(&key) {
      return None;
    }
    cache.fifo.push_back(key.clone());
    cache.entries.insert(key, Rc::clone(&owned));
    if cache.entries.len() > CAPACITY {
      let oldest = cache.fifo.pop_front()?;
      return cache.entries.remove(&oldest);
    }
    None
  });
  drop(evicted);
  Ok(value)
}
