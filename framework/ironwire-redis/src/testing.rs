//! A part of Redis for one test.

use crate::{Redis, RedisConfig, redis};
use std::sync::atomic::{AtomicU32, Ordering};

/// A prefix of its own on the server of `TEST_REDIS_URL`. Tests can run at the same time.
pub struct TestRedis {
    pub config: RedisConfig,
}

impl TestRedis {
    /// # Panics
    ///
    /// If there is no such server.
    pub async fn create() -> TestRedis {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let url = std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL is not set: it is a Redis server for tests, such as redis://127.0.0.1:6379");
        let prefix = format!("test_{}_{}:", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let test = TestRedis { config: RedisConfig::new(url, prefix) };
        // One of a test that failed can have the same prefix.
        test.delete().await;
        test
    }

    pub async fn connect(&self) -> Redis {
        Redis::connect(&self.config).await.expect("cannot connect")
    }

    /// The names of all keys of this test.
    pub async fn keys(&self) -> Vec<String> {
        let redis = self.connect().await;
        let mut all = Vec::new();
        let mut cursor = 0_u64;
        loop {
            let pattern = format!("{}*", self.config.prefix);
            let scan = redis.run(async |mut it| {
                let mut scan = redis::cmd("SCAN");
                scan.arg(cursor).arg("MATCH").arg(pattern).arg("COUNT").arg(1000);
                scan.query_async::<(u64, Vec<String>)>(&mut it).await
            });
            let (next, keys) = scan.await.expect("cannot look for keys");
            all.extend(keys);
            cursor = next;
            if cursor == 0 {
                all.sort();
                all.dedup();
                return all;
            }
        }
    }

    async fn delete(&self) {
        let (redis, keys) = (self.connect().await, self.keys().await);
        for key in keys {
            let gone = redis.run(async |mut it| redis::cmd("DEL").arg(key).query_async::<()>(&mut it).await);
            gone.await.expect("cannot delete a key");
        }
    }

    /// Deletes all keys. Those of a test that fails stay, to look at.
    pub async fn remove(self) {
        self.delete().await;
    }
}
