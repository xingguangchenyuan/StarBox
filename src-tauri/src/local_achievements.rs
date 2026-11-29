//! In-memory discovery/read cache. Only metadata is probed on normal one-second polls.
//! Missing directories and unchanged parse failures back off; file changes bypass backoff.
use std::{collections::HashMap, fs, path::{Path, PathBuf}, sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}}, time::{Duration, Instant, SystemTime}};
use serde::Serialize;

pub type UnlockMap = HashMap<String, Option<String>>;
#[derive(Clone)]
pub struct LocalDefinition {
    pub api_name: String, pub display: String, pub description: String, pub hidden: bool,
    pub icon: Option<PathBuf>, pub icon_gray: Option<PathBuf>,
}
const VERIFY_AFTER: Duration = Duration::from_secs(30);
const MAX_CACHED_GAMES: usize = 128;
fn backoff(attempt: u32, base: u64, cap: u64) -> Duration {
    Duration::from_secs(base.saturating_mul(1u64 << attempt.saturating_sub(1).min(10)).min(cap))
}
// Count cooldown from work completion even on a slow disk; second granularity matches polling.
fn after_work(now: Instant, started: Instant, delay: Duration) -> Instant {
    now + Duration::from_secs(started.elapsed().as_secs()) + delay
}
#[derive(Default)]
struct Counters { directory_scans: AtomicU64, file_parses: AtomicU64, read_cache_hits: AtomicU64, discovery_cache_hits: AtomicU64 }
#[derive(Clone, Default, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheStats { pub directory_scans: u64, pub file_parses: u64, pub read_cache_hits: u64, pub discovery_cache_hits: u64 }
impl Counters {
    fn snapshot(&self) -> CacheStats { CacheStats {
        directory_scans: self.directory_scans.load(Ordering::Relaxed), file_parses: self.file_parses.load(Ordering::Relaxed),
        read_cache_hits: self.read_cache_hits.load(Ordering::Relaxed), discovery_cache_hits: self.discovery_cache_hits.load(Ordering::Relaxed),
    } }
}
#[derive(Clone, PartialEq, Eq)]
struct Identity { appid: i64, root: Option<PathBuf> }
struct Entry { identity: Identity, cache: Arc<Mutex<GameScanCache>>, last_used: Instant }
#[derive(Default)]
pub struct LocalScanCache { games: Mutex<HashMap<String, Entry>>, counters: Arc<Counters> }
impl LocalScanCache {
    pub fn game(&self, game_id: &str, appid: i64, root: Option<&Path>) -> Arc<Mutex<GameScanCache>> {
        let identity = Identity { appid, root: root.map(Path::to_path_buf) };
        let mut games = self.games.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = games.get_mut(game_id) { if entry.identity == identity { entry.last_used = Instant::now(); return entry.cache.clone(); } }
        if !games.contains_key(game_id) && games.len() >= MAX_CACHED_GAMES {
            // Prefer inactive least-recently-used entries; an evicted in-flight Arc remains valid.
            let oldest = games.iter().min_by_key(|(_, entry)| (Arc::strong_count(&entry.cache) > 1, entry.last_used)).map(|(id, _)| id.clone());
            if let Some(oldest) = oldest { games.remove(&oldest); }
        }
        let cache = Arc::new(Mutex::new(GameScanCache::new(identity.root.clone(), self.counters.clone())));
        games.insert(game_id.into(), Entry { identity, cache: cache.clone(), last_used: Instant::now() }); cache
    }
    pub fn invalidate(&self, game_id: &str) { self.games.lock().unwrap_or_else(|e| e.into_inner()).remove(game_id); }
    pub fn clear(&self) { self.games.lock().unwrap_or_else(|e| e.into_inner()).clear(); }
    pub fn refresh_files(&self, game_id: &str) {
        let cache = self.games.lock().unwrap_or_else(|e| e.into_inner()).get(game_id).map(|e| e.cache.clone());
        if let Some(cache) = cache {
            let mut game = cache.lock().unwrap_or_else(|e| e.into_inner());
            game.unlock_files.clear(); game.definitions = CachedRead::default();
        }
    }
    pub fn stats(&self) -> CacheStats { self.counters.snapshot() }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp { len: u64, modified: Option<SystemTime>, created: Option<SystemTime> }
fn fingerprint(paths: &[PathBuf]) -> Vec<Option<FileStamp>> {
    paths.iter().map(|path| fs::metadata(path).ok().filter(|m| m.is_file()).map(|m| FileStamp {
        len: m.len(), modified: m.modified().ok(), created: m.created().ok(),
    })).collect()
}
struct CachedRead<T> { signature: Option<Vec<Option<FileStamp>>>, value: Option<Arc<T>>, next_read: Option<Instant>, failures: u32 }
impl<T> Default for CachedRead<T> {
    fn default() -> Self { Self { signature: None, value: None, next_read: None, failures: 0 } }
}
impl<T> CachedRead<T> {
    fn read(&mut self, paths: &[PathBuf], now: Instant, counters: &Counters, parse: impl FnOnce() -> Option<T>) -> Option<Arc<T>> {
        let before = fingerprint(paths);
        let changed = self.signature.as_ref() != Some(&before);
        if !changed && self.next_read.is_some_and(|next| now < next) {
            counters.read_cache_hits.fetch_add(1, Ordering::Relaxed); return self.value.clone();
        }
        if changed { self.failures = 0; self.value = None; }
        self.signature = Some(before.clone());
        if before.iter().all(Option::is_none) {
            self.value = None; self.next_read = Some(now + VERIFY_AFTER); return None;
        }
        counters.file_parses.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let parsed = parse();
        // Do not cache/use a snapshot that changed while being read (including atomic replacement).
        if fingerprint(paths) != before {
            self.signature = None; self.value = None; self.next_read = None; self.failures = 0; return None;
        }
        match parsed {
            Some(value) => { self.value = Some(Arc::new(value)); self.failures = 0; self.next_read = Some(after_work(now, started, VERIFY_AFTER)); }
            None => { self.value = None; self.failures += 1; self.next_read = Some(after_work(now, started, backoff(self.failures, 2, 30))); }
        }
        self.value.clone()
    }
}
#[derive(Clone, Default)]
pub struct LocalLayout { pub settings_dir: Option<PathBuf>, pub has_local_layout: bool }
#[derive(Default)]
struct Discovery { layout: Option<LocalLayout>, next_scan: Option<Instant>, misses: u32 }
pub struct GameScanCache {
    root: Option<PathBuf>, counters: Arc<Counters>, discovery: Discovery,
    definitions: CachedRead<Vec<LocalDefinition>>, unlock_files: HashMap<PathBuf, CachedRead<UnlockMap>>,
}
impl GameScanCache {
    fn new(root: Option<PathBuf>, counters: Arc<Counters>) -> Self {
        Self { root, counters, discovery: Discovery::default(), definitions: CachedRead::default(), unlock_files: HashMap::new() }
    }
    pub fn layout(&mut self, now: Instant) -> LocalLayout {
        let Some(root) = self.root.as_deref() else { return LocalLayout::default(); };
        if let Some(cached) = &self.discovery.layout {
            let missing_known_dir = cached.settings_dir.as_deref().is_some_and(|path| !path.is_dir());
            let direct = root.join("steam_settings");
            let new_direct_dir = cached.settings_dir.as_ref() != Some(&direct) && direct.is_dir();
            let new_root_ini = !cached.has_local_layout && root.join("steam_emu.ini").is_file();
            let due = self.discovery.next_scan.is_some_and(|next| now >= next);
            if !missing_known_dir && !new_direct_dir && !new_root_ini && !due {
                self.counters.discovery_cache_hits.fetch_add(1, Ordering::Relaxed); return cached.clone();
            }
        }
        self.counters.directory_scans.fetch_add(1, Ordering::Relaxed);
        let started = Instant::now();
        let layout = discover_layout(root);
        if layout.settings_dir.is_some() { self.discovery.misses = 0; self.discovery.next_scan = None; }
        else { self.discovery.misses += 1; self.discovery.next_scan = Some(after_work(now, started, backoff(self.discovery.misses, 30, 300))); }
        crate::diagnostics::info("achievement.scan", &format!("Local layout discovery completed: settings={} emulator={} next_missing_retry_seconds={}",
            layout.settings_dir.is_some(), layout.has_local_layout, if layout.settings_dir.is_some() {0} else {backoff(self.discovery.misses,30,300).as_secs()}));
        self.discovery.layout = Some(layout.clone()); layout
    }
    pub fn read_definitions(&mut self, now: Instant, load: impl FnOnce(&Path) -> Vec<LocalDefinition>) -> Option<Arc<Vec<LocalDefinition>>> {
        let settings = self.layout(now).settings_dir?;
        let paths = [settings.join("achievements.json"), settings.join("achievements.ini")];
        self.definitions.read(&paths, now, &self.counters, || {
            let defs = load(&settings); if defs.is_empty() { None } else { Some(defs) }
        })
    }
    pub fn read_unlocks(&mut self, path: &Path, now: Instant, parse: impl FnOnce(&Path) -> Option<UnlockMap>) -> Option<Arc<UnlockMap>> {
        let paths = [path.to_path_buf()];
        self.unlock_files.entry(path.into()).or_default().read(&paths, now, &self.counters, || parse(path))
    }
}
fn discover_layout(root: &Path) -> LocalLayout {
    if !root.is_dir() { return LocalLayout::default(); }
    let direct = root.join("steam_settings");
    if direct.is_dir() { return LocalLayout { settings_dir: Some(direct), has_local_layout: true }; }
    let mut layout = LocalLayout::default();
    let mut stack = vec![(root.to_path_buf(), 0u32, true)];
    while let Some((dir, depth, allow_definitions)) = stack.pop() {
        if depth > 8 { continue; }
        let Ok(entries) = fs::read_dir(&dir) else { continue; };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else { continue; };
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if kind.is_file() && name == "steam_emu.ini" { layout.has_local_layout = true; }
            if kind.is_dir() {
                if allow_definitions && name == "steam_settings" { return LocalLayout { settings_dir: Some(path), has_local_layout: true }; }
                // Preserve both original pruning rules in a single traversal.
                if ["content", "saved", "intermediate", "deriveddatacache", "cache"].contains(&name.as_str()) { continue; }
                let allow_child_definitions = allow_definitions && !["logs", "crashes", "movies", "audio", "locales", "shadercache"].contains(&name.as_str());
                stack.push((path, depth + 1, allow_child_definitions));
            }
        }
    }
    layout
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self { let root=std::env::temp_dir().join(format!("starbox-scan-test-{}",uuid::Uuid::new_v4())); fs::create_dir(&root).unwrap(); Self(root) }
        fn cache(&self) -> GameScanCache { GameScanCache::new(Some(self.0.clone()), Arc::new(Counters::default())) }
    }
    impl Drop for Fixture { fn drop(&mut self) { let _=fs::remove_dir_all(&self.0); } }
    fn parse(path: &Path) -> Option<UnlockMap> { Some(HashMap::from([(fs::read_to_string(path).ok()?, None)])) }
    #[test] fn slow_io_does_not_consume_the_whole_retry_cooldown() {
        let now=Instant::now(); let started=now-Duration::from_secs(60);
        assert!(after_work(now,started,Duration::from_secs(30)) >= now+Duration::from_secs(90));
    }
    #[test] fn negative_discovery_backs_off_instead_of_walking_each_tick() {
        let root=Fixture::new(); let mut cache=root.cache(); let now=Instant::now();
        for second in 0..30 { assert!(!cache.layout(now+Duration::from_secs(second)).has_local_layout); }
        assert_eq!(cache.counters.snapshot().directory_scans,1);
        cache.layout(now+Duration::from_secs(30)); cache.layout(now+Duration::from_secs(89));
        assert_eq!(cache.counters.snapshot().directory_scans,2);
        cache.layout(now+Duration::from_secs(90)); assert_eq!(cache.counters.snapshot().directory_scans,3);
    }
    #[test] fn successful_discovery_is_reused_until_the_directory_disappears() {
        let root=Fixture::new(); let settings=root.0.join("bin/steam_settings"); fs::create_dir_all(&settings).unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        for second in 0..1000 { assert_eq!(cache.layout(now+Duration::from_secs(second)).settings_dir,Some(settings.clone())); }
        assert_eq!(cache.counters.snapshot().directory_scans,1);
        fs::remove_dir(&settings).unwrap(); assert!(cache.layout(now+Duration::from_secs(1000)).settings_dir.is_none());
        assert_eq!(cache.counters.snapshot().directory_scans,2);
    }
    #[test] fn a_new_direct_settings_folder_bypasses_negative_backoff() {
        let root=Fixture::new(); let mut cache=root.cache(); let now=Instant::now(); cache.layout(now);
        fs::create_dir(root.0.join("steam_settings")).unwrap();
        assert!(cache.layout(now+Duration::from_secs(1)).settings_dir.is_some());
        assert_eq!(cache.counters.snapshot().directory_scans,2);
    }
    #[test] fn combined_discovery_preserves_definition_and_emulator_pruning_rules() {
        let root=Fixture::new(); fs::create_dir_all(root.0.join("logs/steam_settings")).unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        let layout=cache.layout(now); assert!(layout.settings_dir.is_none()); assert!(!layout.has_local_layout);
        fs::write(root.0.join("logs/steam_emu.ini"),"test").unwrap();
        let layout=cache.layout(now+Duration::from_secs(30)); assert!(layout.settings_dir.is_none()); assert!(layout.has_local_layout);
    }
    #[test] fn new_nested_layout_is_detected_on_a_bounded_retry() {
        let root=Fixture::new(); let mut cache=root.cache(); let now=Instant::now(); cache.layout(now);
        fs::create_dir_all(root.0.join("new/bin/steam_settings")).unwrap();
        assert!(cache.layout(now+Duration::from_secs(29)).settings_dir.is_none());
        assert!(cache.layout(now+Duration::from_secs(30)).settings_dir.is_some());
        assert_eq!(backoff(100,30,300),Duration::from_secs(300));
    }
    #[test] fn unchanged_unlock_files_are_parsed_once_not_once_per_tick() {
        let root=Fixture::new(); let file=root.0.join("achievements.json"); fs::write(&file,"first").unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        for second in 0..30 { assert!(cache.read_unlocks(&file,now+Duration::from_secs(second),parse).unwrap().contains_key("first")); }
        assert_eq!(cache.counters.snapshot().file_parses,1); assert_eq!(cache.counters.snapshot().read_cache_hits,29);
        fs::write(&file,"second unlock").unwrap(); assert!(cache.read_unlocks(&file,now+Duration::from_secs(29),parse).unwrap().contains_key("second unlock"));
        assert_eq!(cache.counters.snapshot().file_parses,2);
    }
    #[test] fn parse_failures_back_off_but_a_file_change_retries_immediately() {
        let root=Fixture::new(); let file=root.0.join("state"); fs::write(&file,"bad").unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        assert!(cache.read_unlocks(&file,now, |_|None).is_none());
        for tenth in 1..20 { assert!(cache.read_unlocks(&file,now+Duration::from_millis(tenth*100), |_|panic!("unexpected parse during cooldown")).is_none()); }
        assert!(cache.read_unlocks(&file,now+Duration::from_secs(2), |_|None).is_none());
        fs::write(&file,"complete valid state").unwrap();
        assert!(cache.read_unlocks(&file,now+Duration::from_secs(3),parse).is_some());
        assert_eq!(cache.counters.snapshot().file_parses,3); assert_eq!(backoff(100,2,30),Duration::from_secs(30));
    }
    #[test] fn missing_or_deleted_files_do_not_reuse_stale_unlocks() {
        let root=Fixture::new(); let file=root.0.join("state"); let mut cache=root.cache(); let now=Instant::now();
        assert!(cache.read_unlocks(&file,now, |_|panic!("must not open absent file")).is_none());
        fs::write(&file,"new").unwrap(); assert!(cache.read_unlocks(&file,now+Duration::from_secs(1),parse).is_some());
        fs::remove_file(&file).unwrap(); assert!(cache.read_unlocks(&file,now+Duration::from_secs(2),parse).is_none());
        fs::write(&file,"recreated new state").unwrap(); assert!(cache.read_unlocks(&file,now+Duration::from_secs(3),parse).unwrap().contains_key("recreated new state"));
    }
    #[test] fn periodic_verification_catches_same_size_same_timestamp_edits() {
        let root=Fixture::new(); let file=root.0.join("state"); fs::write(&file,"first").unwrap();
        let modified=fs::metadata(&file).unwrap().modified().unwrap(); let before=fingerprint(&[file.clone()]);
        let mut cache=root.cache(); let now=Instant::now(); cache.read_unlocks(&file,now,parse);
        fs::write(&file,"other").unwrap();
        fs::OpenOptions::new().write(true).open(&file).unwrap().set_times(fs::FileTimes::new().set_modified(modified)).unwrap();
        assert_eq!(fingerprint(&[file.clone()]),before);
        assert!(cache.read_unlocks(&file,now+Duration::from_secs(1),parse).unwrap().contains_key("first"));
        assert!(cache.read_unlocks(&file,now+Duration::from_secs(30),parse).unwrap().contains_key("other"));
    }
    #[test] fn unstable_file_is_not_applied_or_cached() {
        let root=Fixture::new(); let file=root.0.join("state"); fs::write(&file,"old").unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        assert!(cache.read_unlocks(&file,now, |path| { let value=parse(path); fs::write(path,"replacement state").unwrap(); value }).is_none());
        assert!(cache.read_unlocks(&file,now+Duration::from_secs(1),parse).unwrap().contains_key("replacement state"));
    }
    #[test] fn invalidation_and_identity_changes_never_reuse_the_previous_game_cache() {
        let root=Fixture::new(); let registry=LocalScanCache::default();
        let first=registry.game("one",1,Some(&root.0)); assert!(Arc::ptr_eq(&first,&registry.game("one",1,Some(&root.0))));
        let remapped=registry.game("one",2,Some(&root.0)); assert!(!Arc::ptr_eq(&first,&remapped));
        let moved=registry.game("one",2,Some(&root.0.join("moved"))); assert!(!Arc::ptr_eq(&moved,&remapped));
        registry.invalidate("one"); assert!(!Arc::ptr_eq(&moved,&registry.game("one",2,Some(&root.0.join("moved")))));
        let other=registry.game("two",1,None); registry.clear(); assert!(!Arc::ptr_eq(&other,&registry.game("two",1,None)));
    }
    #[test] fn definitions_are_cached_and_new_definition_files_are_detected() {
        let root=Fixture::new(); let settings=root.0.join("steam_settings"); fs::create_dir(&settings).unwrap();
        let mut cache=root.cache(); let now=Instant::now();
        assert!(cache.read_definitions(now, |_|panic!("must not read absent definitions")).is_none());
        fs::write(settings.join("achievements.json"),"[]").unwrap();
        let load=|_:&Path|vec![LocalDefinition {api_name:"a".into(),display:"a".into(),description:String::new(),hidden:false,icon:None,icon_gray:None}];
        assert_eq!(cache.read_definitions(now+Duration::from_secs(1),load).unwrap().len(),1);
        assert_eq!(cache.read_definitions(now+Duration::from_secs(2), |_|panic!("unchanged definitions reloaded")).unwrap().len(),1);
        assert_eq!(cache.counters.snapshot().directory_scans,1); assert_eq!(cache.counters.snapshot().file_parses,1);
    }
    #[test] fn cache_is_bounded_and_prefers_evicting_inactive_games() {
        let registry=LocalScanCache::default(); let hot=registry.game("hot",1,None);
        for id in 0..(MAX_CACHED_GAMES*2) { registry.game(&format!("cold-{id}"),2,None); }
        assert_eq!(registry.games.lock().unwrap().len(),MAX_CACHED_GAMES);
        assert!(Arc::ptr_eq(&hot,&registry.game("hot",1,None)));
    }
    #[test] fn final_refresh_forces_file_read_without_rewalking_game_directory() {
        let root=Fixture::new(); fs::create_dir(root.0.join("steam_settings")).unwrap();
        let registry=LocalScanCache::default(); let cached=registry.game("one",1,Some(&root.0)); let now=Instant::now();
        let file=root.0.join("state"); fs::write(&file,"new").unwrap();
        { let mut game=cached.lock().unwrap(); game.layout(now); game.read_unlocks(&file,now,parse); }
        registry.refresh_files("one");
        { let mut game=cached.lock().unwrap(); game.layout(now+Duration::from_secs(1)); game.read_unlocks(&file,now+Duration::from_secs(1),parse); }
        assert_eq!(registry.stats().directory_scans,1); assert_eq!(registry.stats().file_parses,2);
    }
}
