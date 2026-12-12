// Copyright (c) Microsoft Corporation.
// Licensed under the MIT License.

//! Order-preserving scoped thread-pool helpers for deterministic codegen parallelism.

use std::sync::atomic::{AtomicUsize, Ordering};

/// Compute bounded worker count for `task_count` items.
pub fn worker_count(task_count: usize) -> usize {
    if task_count <= 1 {
        return 1;
    }
    let cpus = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    cpus.min(task_count)
}

/// Map `items` across up to `max_workers` scoped threads (using `init_thread`
/// once per worker) and return results in exact input index order.
pub fn map_indexed_with_init_and_workers<T: Sync, R: Send, I, F>(
    items: &[T],
    max_workers: usize,
    init_thread: I,
    f: F,
) -> Vec<R>
where
    I: Fn() + Sync,
    F: Fn(&T) -> R + Sync,
{
    let workers = max_workers.min(items.len()).max(1);
    if workers <= 1 {
        init_thread();
        return items.iter().map(&f).collect();
    }
    let next = AtomicUsize::new(0);
    let batches: Vec<Vec<(usize, R)>> = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            let next = &next;
            let init_thread = &init_thread;
            let f = &f;
            handles.push(scope.spawn(move || {
                init_thread();
                let mut local = Vec::new();
                loop {
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= items.len() {
                        break;
                    }
                    local.push((idx, f(&items[idx])));
                }
                local
            }));
        }
        handles
            .into_iter()
            .map(|handle| handle.join().expect("codegen worker thread panicked"))
            .collect()
    });
    let mut ordered: Vec<Option<R>> = (0..items.len()).map(|_| None).collect();
    for batch in batches {
        for (idx, value) in batch {
            ordered[idx] = Some(value);
        }
    }
    ordered
        .into_iter()
        .map(|item| item.expect("every parallel work item must produce a result"))
        .collect()
}

/// Map `items` across available hardware parallelism with per-worker init,
/// returning results in exact input index order.
pub fn map_indexed_with_init<T: Sync, R: Send, I, F>(items: &[T], init_thread: I, f: F) -> Vec<R>
where
    I: Fn() + Sync,
    F: Fn(&T) -> R + Sync,
{
    map_indexed_with_init_and_workers(items, worker_count(items.len()), init_thread, f)
}

/// Map `items` across available hardware parallelism, returning results in
/// exact input index order.
pub fn map_indexed<T: Sync, R: Send, F>(items: &[T], f: F) -> Vec<R>
where
    F: Fn(&T) -> R + Sync,
{
    map_indexed_with_init(items, || {}, f)
}
