//! Card images: a disk cache filled from Scryfall's CDN by a small pool of
//! download threads ([`ImageStore`]), and a bounded in-memory cache of decoded
//! images for GPUI ([`LruImageCache`]).
//!
//! Views ask the store for an image during render. A cached file is returned
//! right away; otherwise a download is queued and the store notifies its
//! observers when it lands, so they re-render and pick up the file.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Global, ImageCache, ImageCacheError, ImageCacheItem,
    Img, RenderImage, Resource, Task, Window, hash, img,
};
use scrollrack_core::model::Foiling;

use crate::foil::{FoilSource, FoiledImage};

const DOWNLOAD_THREADS: usize = 6;
/// Pending downloads beyond this are dropped, oldest first (they are
/// re-requested if their card is still on screen).
const MAX_QUEUED: usize = 300;
/// Card images are ~100 KB; anything much bigger isn't an image we want.
const MAX_IMAGE_BYTES: u64 = 10 * 1024 * 1024;
const USER_AGENT: &str = "scrollrack/0.1";
/// Requests made within this window are served in order; newer windows first.
/// That way the cards on screen now load before ones scrolled past, and a
/// grid fills in reading order.
const BATCH_WINDOW: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageSize {
    /// 488×680.
    Normal,
    /// 672×936.
    Large,
    /// The art alone, ~626×457 (deck tiles).
    ArtCrop,
    /// A set symbol (SVG).
    SetIcon,
}

impl ImageSize {
    fn as_str(self) -> &'static str {
        match self {
            ImageSize::Normal => "normal",
            ImageSize::Large => "large",
            ImageSize::ArtCrop => "art_crop",
            ImageSize::SetIcon => "set_icon",
        }
    }

    fn extension(self) -> &'static str {
        match self {
            ImageSize::Normal | ImageSize::Large | ImageSize::ArtCrop => "jpg",
            ImageSize::SetIcon => "svg",
        }
    }
}

/// One image of one printing. `face` is 0 for a card's main image.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub card_id: String,
    pub face: usize,
    pub size: ImageSize,
}

impl ImageKey {
    pub fn new(card_id: &str, face: usize, size: ImageSize) -> Self {
        Self {
            card_id: card_id.to_string(),
            face,
            size,
        }
    }

    fn file_name(&self) -> String {
        // Scryfall ids are UUIDs; keep only safe characters regardless.
        let id: String = self
            .card_id
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        format!(
            "{id}-{}-{}.{}",
            self.face,
            self.size.as_str(),
            self.size.extension()
        )
    }
}

#[derive(Debug, Clone)]
pub enum ImageState {
    Ready(Arc<Path>),
    Loading,
    Unavailable,
}

enum Entry {
    Ready(Arc<Path>),
    Pending,
    Failed,
}

struct Job {
    key: ImageKey,
    url: String,
    dest: PathBuf,
    batch: u64,
    seq: u64,
}

#[derive(Default)]
struct Queue {
    jobs: Mutex<Vec<Job>>,
    ready: Condvar,
}

struct Done {
    key: ImageKey,
    /// The job's.
    seq: u64,
    result: Result<PathBuf, String>,
}

pub struct ImageStore {
    dir: PathBuf,
    entries: HashMap<ImageKey, Entry>,
    queue: Arc<Queue>,
    started: Instant,
    seq: u64,
    /// Downloads up to this one are from before the images were cleared.
    cleared: u64,
    _receive: Task<()>,
}

struct GlobalImageStore(Entity<ImageStore>);

impl Global for GlobalImageStore {}

/// Create the app-wide store and start the download threads.
pub fn init(cx: &mut App) {
    let store = cx.new(ImageStore::new);
    cx.set_global(GlobalImageStore(store));
}

impl ImageStore {
    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalImageStore>().0.clone()
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let dir = image_dir();
        if let Err(e) = fs::create_dir_all(&dir) {
            eprintln!("image cache: can't create {}: {e}", dir.display());
        }

        let queue = Arc::new(Queue::default());
        let (tx, mut rx) = mpsc::unbounded::<Done>();
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .user_agent(USER_AGENT)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(60)))
            .build()
            .into();
        for i in 0..DOWNLOAD_THREADS {
            let queue = queue.clone();
            let tx = tx.clone();
            let agent = agent.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("image-download-{i}"))
                .spawn(move || download_worker(&queue, &tx, &agent));
            if let Err(e) = spawned {
                eprintln!("image cache: can't start download thread: {e}");
            }
        }

        let receive = cx.spawn(async move |this, cx| {
            while let Some(done) = rx.next().await {
                if this.update(cx, |store, cx| store.finish(done, cx)).is_err() {
                    break;
                }
            }
        });

        Self {
            dir,
            entries: HashMap::new(),
            queue,
            started: Instant::now(),
            seq: 0,
            cleared: 0,
            _receive: receive,
        }
    }

    /// The image for `key`, queueing a download from `url` if it isn't on
    /// disk yet. Cheap enough to call on every render.
    pub fn request(&mut self, key: &ImageKey, url: &str) -> ImageState {
        match self.entries.get(key) {
            Some(Entry::Pending) => return ImageState::Loading,
            Some(Entry::Failed) => return ImageState::Unavailable,
            Some(Entry::Ready(_)) | None => {}
        }
        if let Some(path) = self.ready(key) {
            return ImageState::Ready(path);
        }

        let dest = self.dir.join(key.file_name());
        if !url.starts_with("https://") {
            eprintln!("image {}: not an https url: {url}", key.file_name());
            self.entries.insert(key.clone(), Entry::Failed);
            return ImageState::Unavailable;
        }

        self.seq += 1;
        let job = Job {
            key: key.clone(),
            url: url.to_string(),
            dest,
            batch: (self.started.elapsed().as_millis() / BATCH_WINDOW.as_millis()) as u64,
            seq: self.seq,
        };
        let dropped = {
            let mut jobs = self
                .queue
                .jobs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            jobs.push(job);
            let dropped = if jobs.len() > MAX_QUEUED {
                // Jobs are pushed in priority order, so the oldest is first.
                Some(jobs.remove(0).key)
            } else {
                None
            };
            self.queue.ready.notify_one();
            dropped
        };
        if let Some(dropped) = dropped {
            self.entries.remove(&dropped);
        }
        self.entries.insert(key.clone(), Entry::Pending);
        ImageState::Loading
    }

    /// The image for `key` if it's there already. Nothing is downloaded.
    pub fn ready(&mut self, key: &ImageKey) -> Option<Arc<Path>> {
        match self.entries.get(key) {
            Some(Entry::Ready(path)) => return Some(path.clone()),
            Some(Entry::Pending | Entry::Failed) => return None,
            None => {}
        }
        let path = self.dir.join(key.file_name());
        path.is_file().then(|| {
            let path: Arc<Path> = path.into();
            self.entries.insert(key.clone(), Entry::Ready(path.clone()));
            path
        })
    }

    /// How to find out what the images take on the disk, in bytes; takes a
    /// moment.
    pub fn size(&self) -> impl FnOnce() -> u64 + Send + use<> {
        let dir = self.dir.clone();
        move || dir_size(&dir)
    }

    /// Forget all images; they're downloaded again when they're asked for.
    /// Returns what deletes the files, which takes a moment.
    pub fn clear(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl FnOnce() -> io::Result<()> + Send + use<> {
        // Moved out of the way first, so that none is found while it's being
        // deleted.
        let old = self.dir.with_extension("old");
        let moved = move_into(&self.dir, &old).and_then(|()| fs::create_dir_all(&self.dir));
        if moved.is_ok() {
            self.cleared = self.seq;
            self.entries.retain(|_, e| matches!(e, Entry::Pending));
            cx.notify();
        }
        move || {
            moved?;
            fs::remove_dir_all(&old)
        }
    }

    fn finish(&mut self, done: Done, cx: &mut Context<Self>) {
        if done.seq <= self.cleared {
            // Its file may be gone. Views ask for it again if they need it.
            self.entries.remove(&done.key);
            cx.notify();
            return;
        }
        let entry = match done.result {
            Ok(path) => Entry::Ready(path.into()),
            Err(e) => {
                eprintln!("image download failed for {}: {e}", done.key.file_name());
                Entry::Failed
            }
        };
        self.entries.insert(done.key, entry);
        cx.notify();
    }
}

/// Move the directory `dir` into `old`, next to what an earlier clearing that
/// was cut short left there.
fn move_into(dir: &Path, old: &Path) -> io::Result<()> {
    fs::create_dir_all(old)?;
    let free = (0..).map(|i| old.join(i.to_string())).find(|p| !p.exists());
    fs::rename(dir, free.expect("a free name"))
}

/// The size of the files in `dir`, in bytes.
fn dir_size(dir: &Path) -> u64 {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    files
        .filter_map(|file| file.metadata().ok())
        .filter(|file| file.is_file())
        .map(|file| file.len())
        .sum()
}

fn image_dir() -> PathBuf {
    cache_dir().join("images")
}

/// Where the app keeps what it can download again: `~/Library/Caches/scrollrack`
/// on macOS, the XDG cache dir on Linux, `%LOCALAPPDATA%` on Windows; the temp
/// dir if none of those is known.
pub fn cache_dir() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = if cfg!(target_os = "macos") {
        std::env::home_dir().map(|h| h.join("Library/Caches"))
    } else if cfg!(target_os = "windows") {
        env("LOCALAPPDATA")
    } else {
        env("XDG_CACHE_HOME").or_else(|| std::env::home_dir().map(|h| h.join(".cache")))
    };
    base.unwrap_or_else(std::env::temp_dir).join("scrollrack")
}

fn download_worker(queue: &Queue, tx: &mpsc::UnboundedSender<Done>, agent: &ureq::Agent) {
    loop {
        let job = {
            let mut jobs = queue.jobs.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                // Newest batch first; within a batch, first requested first.
                let next = jobs
                    .iter()
                    .enumerate()
                    .max_by_key(|(_, j)| (j.batch, std::cmp::Reverse(j.seq)))
                    .map(|(i, _)| i);
                match next {
                    Some(i) => break jobs.remove(i),
                    None => {
                        jobs = queue
                            .ready
                            .wait(jobs)
                            .unwrap_or_else(PoisonError::into_inner)
                    }
                }
            }
        };
        let result = download(agent, &job.url, &job.dest).map(|()| job.dest);
        if tx
            .unbounded_send(Done {
                key: job.key,
                seq: job.seq,
                result,
            })
            .is_err()
        {
            return;
        }
    }
}

fn download(agent: &ureq::Agent, url: &str, dest: &Path) -> Result<(), String> {
    let response = agent
        .get(url)
        .header("Accept", "image/*")
        .call()
        .map_err(|e| e.to_string())?;
    // Write to a temp file and rename, so a partial download never looks cached.
    let tmp = dest.with_extension(format!("{}.part", std::process::id()));
    let written = (|| -> io::Result<()> {
        let mut body = response.into_body().into_reader().take(MAX_IMAGE_BYTES);
        let mut file = File::create(&tmp)?;
        io::copy(&mut body, &mut file)?;
        fs::rename(&tmp, dest)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    Ok(())
}

/// A card's image file as an element, with the foil it has, if any, on it.
pub fn card_image(
    path: Arc<Path>,
    foiling: Option<Foiling>,
    decoded: &Entity<LruImageCache>,
) -> Img {
    let Some(foiling) = foiling else {
        return img(path).image_cache(decoded);
    };
    let (source, decoded) = ((path, foiling), decoded.clone());
    img(move |window: &mut Window, cx: &mut App| {
        decoded.update(cx, |cache, cx| cache.foiled(&source, window, cx))
    })
}

type Decoded = Result<Arc<RenderImage>, ImageCacheError>;

enum Item {
    Plain(ImageCacheItem),
    /// GPUI keeps it as long as it's here.
    Foiled(FoilSource),
}

impl Item {
    /// The image, if it's there.
    fn take(self, cx: &mut App) -> Option<Arc<RenderImage>> {
        let image = match self {
            Item::Plain(item) => item.get(),
            Item::Foiled(source) => {
                let image = cx.fetch_asset::<FoiledImage>(&source);
                cx.remove_asset::<FoiledImage>(&source);
                image
            }
        };
        image?.ok()
    }
}

/// Decoded images kept in memory, least recently used evicted first.
///
/// Without an explicit cache, `img()` keeps every decoded image for the life
/// of the app (~1.3 MB each at "normal" size), which adds up quickly while
/// searching. Pass this to `img(..).image_cache(..)`.
pub struct LruImageCache {
    /// What it's made for.
    usual: usize,
    capacity: usize,
    /// Most recently used last.
    order: Vec<u64>,
    items: HashMap<u64, Item>,
}

impl LruImageCache {
    pub fn new(capacity: usize, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| {
            for (_, item) in this.items.drain() {
                if let Some(image) = item.take(cx) {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        Self {
            usual: capacity,
            capacity,
            order: Vec::with_capacity(capacity),
            items: HashMap::with_capacity(capacity),
        }
    }

    /// Make room for at least `images`, until this is called again. A view
    /// that draws more of them at once than are kept would decode them over
    /// and over.
    pub fn reserve(&mut self, images: usize) {
        self.capacity = self.usual.max(images);
    }

    /// Like [`ImageCache::load`], for an image with a foil on it.
    pub fn foiled(
        &mut self,
        source: &FoilSource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Decoded> {
        let key = hash(source);
        if !self.used(key) {
            self.insert(key, Item::Foiled(source.clone()), window, cx);
        }
        window.use_asset::<FoiledImage>(source, cx)
    }

    /// Whether it's kept. If so, it's the one used last now.
    fn used(&mut self, key: u64) -> bool {
        if !self.items.contains_key(&key) {
            return false;
        }
        if let Some(pos) = self.order.iter().position(|k| *k == key) {
            self.order.remove(pos);
        }
        self.order.push(key);
        true
    }

    fn insert(&mut self, key: u64, item: Item, window: &mut Window, cx: &mut App) {
        while self.order.len() >= self.capacity {
            let oldest = self.order.remove(0);
            if let Some(image) = self.items.remove(&oldest).and_then(|item| item.take(cx)) {
                cx.drop_image(image, Some(window));
            }
        }
        self.items.insert(key, item);
        self.order.push(key);
    }
}

impl ImageCache for LruImageCache {
    fn load(&mut self, resource: &Resource, window: &mut Window, cx: &mut App) -> Option<Decoded> {
        let key = hash(resource);
        if !self.used(key) {
            // The item starts the load; `use_image` re-renders the current
            // view once the image is decoded.
            let item = Item::Plain(ImageCacheItem::new(resource, cx));
            self.insert(key, item, window, cx);
        }
        match self.items.get(&key)? {
            Item::Plain(item) => item.use_image(window),
            Item::Foiled(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Never on the real directory: it's the user's.
    #[test]
    fn a_directory_is_measured_and_moved_away() {
        let root = std::env::temp_dir().join(format!("scrollrack-images-{}", std::process::id()));
        let (dir, old) = (root.join("images"), root.join("images.old"));
        let _ = fs::remove_dir_all(&root);
        assert_eq!(dir_size(&dir), 0);
        // Twice, as if the first time was cut short before the deleting.
        for i in 0..2 {
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("a.jpg"), [0; 10]).unwrap();
            fs::write(dir.join("b.jpg"), [0; 5]).unwrap();
            assert_eq!(dir_size(&dir), 15);
            move_into(&dir, &old).unwrap();
            assert!(!dir.exists());
            assert_eq!(dir_size(&old.join(i.to_string())), 15);
        }
        fs::remove_dir_all(&root).unwrap();
    }
}
