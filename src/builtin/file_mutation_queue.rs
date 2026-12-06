use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex, Weak};

/// Per-key async mutexes, held weakly so idle files drop their lock eagerly.
///
/// A per-key `tokio::sync::Mutex` makes waiting cancellation-safe: dropping a
/// waiter's future only removes it from the lock queue and never releases the
/// lock out from under the running holder (the old `Notify` chain could let a
/// cancelled waiter delete the newest slot and unblock the next operation while
/// the previous one was still writing the same file).
static FILE_LOCKS: LazyLock<Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Normalize a path for use as a queue key.
///
/// 规范化（含符号链接）后 `src/a.rs` 与 `./src/a.rs` 才落到同一个队列；
/// 文件尚未创建时 `resolve_and_canonicalize` 会回退到解析出的绝对路径。
fn normalize_path_key(path: &str, cwd: &Path) -> String {
    crate::util::paths::resolve_and_canonicalize(path, cwd)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Serialize file mutation operations targeting the same file.
///
/// Operations for different files still run in parallel. This mirrors pi's
/// `withFileMutationQueue` in file-mutation-queue.ts.
///
/// The implementation uses one `tokio::sync::Mutex` per key, held weakly in a
/// global map. Locking is cancellation-safe: if a waiting future is dropped,
/// only that waiter leaves the queue; the current holder keeps the lock and
/// the next waiter cannot run until it is released.
pub async fn with_file_mutation_queue<T, E, F, Fut>(
    file_path: &str,
    cwd: &Path,
    f: F,
) -> Result<T, E>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let key = normalize_path_key(file_path, cwd);

    // ── Resolve (or create) the per-key lock ───────────────────
    let lock = {
        let mut map = FILE_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&key).and_then(Weak::upgrade) {
            Some(existing) => existing,
            None => {
                let created = Arc::new(tokio::sync::Mutex::new(()));
                map.insert(key.clone(), Arc::downgrade(&created));
                created
            }
        }
    };

    // ── Wait for our turn ──────────────────────────────────────
    // The guard is dropped on normal return, cancellation or panic; tokio's
    // mutex then hands the lock to the next waiter.
    let _guard = lock.lock().await;

    // ── Run the operation ──────────────────────────────────────
    let result = f().await;

    // ── Opportunistic cleanup ──────────────────────────────────
    // 在 map 锁内检查引用计数：新 waiter 必须先拿到 map 锁才能升级 Weak，
    // 因此“仍是同一个 lock 且只有当前持有者”时移除不会让后继并发。
    if let Ok(mut map) = FILE_LOCKS.lock()
        && Arc::strong_count(&lock) == 1
        && map
            .get(&key)
            .is_some_and(|weak| Weak::ptr_eq(weak, &Arc::downgrade(&lock)))
    {
        map.remove(&key);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    #[tokio::test]
    async fn runs_without_previous() {
        let cwd = Path::new("/tmp");
        let mut ran = false;
        with_file_mutation_queue("/tmp/test_file_1.txt", cwd, || async {
            ran = true;
            Ok::<_, String>(42)
        })
        .await
        .unwrap();
        assert!(ran);
    }

    #[tokio::test]
    async fn serializes_concurrent_access() {
        let cwd = Path::new("/tmp");
        let counter = Arc::new(AtomicUsize::new(0));
        let max = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..10 {
            let c = counter.clone();
            let m = max.clone();
            handles.push(tokio::spawn(async move {
                with_file_mutation_queue("/tmp/test_serial.txt", cwd, || async {
                    let v = c.fetch_add(1, Ordering::SeqCst) + 1;
                    // Track the maximum concurrent count
                    let prev_max = m.fetch_max(v, Ordering::SeqCst);
                    // Simulate work
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    c.fetch_sub(1, Ordering::SeqCst);
                    // If max concurrent > 1, the queue didn't work
                    if prev_max >= 1 && v > 1 {
                        panic!("concurrent access detected: v={}", v);
                    }
                    Ok::<_, String>(())
                })
                .await
                .unwrap();
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        // Max concurrent should be 1 (serialized)
        assert_eq!(max.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn different_files_run_in_parallel() {
        let cwd = Path::new("/tmp");
        let start = std::time::Instant::now();

        let mut handles = Vec::new();
        for i in 0..5 {
            handles.push(tokio::spawn(async move {
                with_file_mutation_queue(&format!("/tmp/parallel_{}.txt", i), cwd, || async {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Ok::<_, String>(i)
                })
                .await
                .unwrap()
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        // All 5 ran in parallel, so total time should be ~50ms not ~250ms
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_millis(150),
            "took too long: {:?} — files ran sequentially instead of in parallel",
            elapsed
        );
    }

    #[tokio::test]
    async fn returns_value() {
        let cwd = Path::new("/tmp");
        let result: Result<i32, String> =
            with_file_mutation_queue("/tmp/retval.txt", cwd, || async { Ok(99) }).await;
        assert_eq!(result.unwrap(), 99);
    }

    #[tokio::test]
    async fn propagates_error() {
        let cwd = Path::new("/tmp");
        let result: Result<i32, String> =
            with_file_mutation_queue("/tmp/error.txt", cwd, || async { Err("oops".to_string()) })
                .await;
        assert!(result.is_err());
        assert_eq!(result.unwrap_err(), "oops");
    }

    #[tokio::test]
    async fn chains_correctly() {
        // Test that three operations on the same file run in order
        let cwd = Path::new("/tmp");
        let order = Arc::new(std::sync::Mutex::new(Vec::new()));

        let mut handles = Vec::new();
        for i in 0..3 {
            let o = order.clone();
            handles.push(tokio::spawn(async move {
                with_file_mutation_queue("/tmp/chaining.txt", cwd, || async {
                    // Simulate variable work time
                    tokio::time::sleep(Duration::from_millis(10 * (3 - i))).await;
                    o.lock().unwrap().push(i);
                    Ok::<_, String>(())
                })
                .await
                .unwrap()
            }));
        }

        for handle in handles {
            handle.await.unwrap();
        }

        // Despite task 0 having the longest sleep (30ms),
        // task 1 (20ms) and 2 (10ms) should execute AFTER task 0
        // because they're serialized
        let order = order.lock().unwrap();
        assert_eq!(*order, vec![0, 1, 2], "operations executed out of order");
    }

    /// 不同写法的同一路径必须落到同一个队列 key。
    #[test]
    fn equivalent_paths_normalize_to_one_key() {
        let cwd = std::env::temp_dir();
        let name = format!("rab_queue_key_probe_{}.txt", std::process::id());
        let file = cwd.join(&name);
        std::fs::write(&file, "x").unwrap();

        let plain = normalize_path_key(&name, &cwd);
        let dotted = normalize_path_key(&format!("./{name}"), &cwd);
        assert_eq!(plain, dotted);

        let _ = std::fs::remove_file(&file);
    }

    /// A 运行、B 等待后取消时，C 不能趁 B 被移除而与 A 并发；
    /// C 必须等 A 真正释放后才能执行。
    #[tokio::test]
    async fn cancelled_waiter_does_not_admit_the_next_waiter() {
        let cwd = Path::new("/tmp");
        let path = "/tmp/rab_queue_cancel_exclusion_probe.txt";
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        // A 持有锁并保持运行。
        let (s, r) = (started.clone(), release.clone());
        let first = tokio::spawn(async move {
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async move {
                s.notify_one();
                r.notified().await;
                Ok(())
            })
            .await
            .unwrap();
        });
        started.notified().await;

        // B 进入等待队列后被取消。
        let second = tokio::spawn(async move {
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async { Ok(()) })
                .await
                .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        second.abort();
        let _ = second.await;

        // C 在 B 取消后排队；A 仍持锁时绝不能执行。
        let third_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = third_ran.clone();
        let third = tokio::spawn(async move {
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async move {
                flag.store(true, Ordering::SeqCst);
                Ok(())
            })
            .await
            .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !third_ran.load(Ordering::SeqCst),
            "C 必须在 A 释放锁之前等待"
        );
        assert!(!third.is_finished());

        release.notify_one();
        first.await.unwrap();
        third.await.unwrap();
        assert!(third_ran.load(Ordering::SeqCst));
    }

    /// 等待中的 future 被取消（或 panic）后，同文件的下一次操作不得永久挂起。
    #[tokio::test]
    async fn cancelled_waiter_does_not_strand_the_queue() {
        let cwd = Path::new("/tmp");
        let path = "/tmp/rab_queue_cancel_probe.txt";
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());

        let (s, r) = (started.clone(), release.clone());
        let first = tokio::spawn(async move {
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async move {
                s.notify_one();
                r.notified().await;
                Ok(())
            })
            .await
            .unwrap();
        });
        started.notified().await;

        // 第二个操作进入等待后被取消（模拟 future 被 drop）。
        let second = tokio::spawn(async move {
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async { Ok(()) })
                .await
                .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        second.abort();
        let _ = second.await;

        release.notify_one();
        first.await.unwrap();

        // 第三个操作必须能完成，而不是等一个永远不会到来的 signal。
        let third = tokio::time::timeout(
            Duration::from_secs(2),
            with_file_mutation_queue::<(), String, _, _>(path, cwd, || async { Ok(()) }),
        )
        .await;
        assert!(third.is_ok(), "queue stranded by a cancelled waiter");
        assert!(third.unwrap().is_ok());
    }
}
