//! `o`: the folder and the files a container or a stack comes from
//! (HDIR-444), asked for on a worker.

use super::*;
use crate::docker_places::Place;
use crate::docker_run::fetch_places;

pub type Found = Result<Vec<Place>, String>;

/// Questions on their way at once (a held `o` gives each up for the next).
const AT_ONCE: usize = 4;
/// Containers of a stack that are asked about.
const OF_A_STACK: usize = 50;

/// A question on its way; dropped, its command ends.
pub(super) struct Asked {
    /// The container or the stack.
    name: String,
    rx: Receiver<Found>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Asked {
    fn drop(&mut self) {
        self.cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl DockerPane {
    /// Whose places `o` would ask for, or why of none.
    fn what_to_ask(&self) -> Result<(String, Vec<String>), Outcome> {
        Ok(match self.lines.get(self.cursor) {
            Some(Line::One(i)) => {
                let c = &self.rows[*i];
                (c.name.clone(), vec![c.id.clone()])
            }
            Some(Line::Stack(Head {
                name: Some(name), ..
            })) => {
                let of_it = self.order.iter().map(|&i| &self.rows[i]);
                let of_it = of_it.filter(|c| c.stack.as_ref() == Some(name));
                let ids = of_it.take(OF_A_STACK).map(|c| c.id.clone());
                (name.clone(), ids.collect())
            }
            _ => return Err(self.on_a_stack()),
        })
    }

    /// Too many workers still answer what was asked before.
    fn askers_full(&self) -> bool {
        Arc::strong_count(&self.askers) > AT_ONCE
    }

    pub(super) fn why_no_places(&self) -> Option<String> {
        match self.what_to_ask() {
            Err(Outcome::Notice(why)) => Some(why),
            _ => self.askers_full().then(|| busy().into()),
        }
    }

    /// Ask where what is under the cursor comes from.
    pub(super) fn ask_places(&mut self) -> Outcome {
        let (name, ids) = match self.what_to_ask() {
            Ok(what) => what,
            Err(out) => return out,
        };
        self.asked = None;
        if self.askers_full() {
            return Outcome::Notice(busy().into());
        }
        // (quitting waits for it as for a reader of the list)
        let counted = (Arc::clone(&self.askers), self.readers.upgrade());
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (t, stop) = (Arc::clone(&self.transport), Arc::clone(&cancel));
        std::thread::spawn(move || {
            let _counted = counted;
            let _ = tx.send(fetch_places(&*t, &ids, &stop));
        });
        self.asked = Some(Asked { name, rx, cancel });
        Outcome::Notice(asking().into())
    }

    /// The answer, if it came: of which container or stack, and its places.
    pub fn take_places(&mut self) -> Option<(String, Found)> {
        let found = match self.asked.as_ref()?.rx.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err(t("수집이 중단됨", "collection was interrupted").into())
            }
        };
        let asked = self.asked.take()?;
        Some((asked.name.clone(), found))
    }

    pub fn places_asked(&self) -> bool {
        self.asked.is_some()
    }

    /// The question is given up; true when there was one.
    pub fn forget_places(&mut self) -> bool {
        self.asked.take().is_some()
    }
}

fn asking() -> &'static str {
    t(
        "폴더 찾는 중… (아무 키나 누르면 취소)",
        "Looking for the folder… (any key cancels)",
    )
}
