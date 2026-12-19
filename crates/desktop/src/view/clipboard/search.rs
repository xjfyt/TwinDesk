//! Keep only offsets between renders. Large queries run outside the GPUI
//! thread, dropping the old results as soon as the source or query changes.
use super::*;

type Hits = Arc<[(usize, usize)]>;
const SYNC_LIMIT: usize = 128 * 1024;

#[derive(Default)]
pub(in crate::view) struct Matches {
    source: Option<Weak<[Entry]>>,
    query: String,
    hits: Hits,
    generation: Arc<()>,
    pending: Option<Task<()>>,
}

impl Matches {
    pub(in crate::view) fn lookup(
        &mut self,
        entries: &Arc<[Entry]>,
        query: String,
        cx: &mut Context<Self>,
    ) -> (Hits, bool) {
        let source = Arc::downgrade(entries);
        if self.query == query && self.source.as_ref().is_some_and(|old| old.ptr_eq(&source)) {
            return (self.hits.clone(), self.pending.is_some());
        }
        self.pending = None;
        self.source = Some(source.clone());
        self.query = query;
        self.generation = Arc::new(());
        let guard = Arc::downgrade(&self.generation);
        let bytes: usize = entries
            .iter()
            .filter(|e| e.thumbnail.is_none())
            .map(|e| e.bytes)
            .sum();
        if self.query.is_empty() || bytes <= SYNC_LIMIT {
            self.hits = scan(entries, &self.query, &guard);
            return (self.hits.clone(), false);
        }
        self.hits = Hits::default();
        let query = self.query.clone();
        self.pending = Some(cx.spawn(async move |this, cx| {
            // Empty searches and short histories remain instant. For large
            // ones, coalesce keystrokes without holding old clipboard data.
            cx.background_executor()
                .timer(Duration::from_millis(65))
                .await;
            let scan_guard = guard.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let entries = source.upgrade()?;
                    Some(scan(&entries, &query, &scan_guard))
                })
                .await;
            if let Some(hits) = result {
                let _ = this.update(cx, |state, cx| {
                    if guard.strong_count() != 0 {
                        state.hits = hits;
                        state.pending = None;
                        cx.notify();
                    }
                });
            }
        }));
        (self.hits.clone(), true)
    }
}

fn scan(entries: &[Entry], query: &str, generation: &Weak<()>) -> Hits {
    entries
        .iter()
        .enumerate()
        .take_while(|_| generation.strong_count() != 0)
        .filter_map(|(i, entry)| entry.match_offset(query).map(|offset| (i, offset)))
        .collect()
}
