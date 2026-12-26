//! The modes of the quick-open box that ask the language servers: `@` lists the symbols of the file in
//! front, `%` searches those of the folder, and [`open_places`] shows places that were found already.

use baton_bridge::lsp::WorkspaceSymbol;

use super::*;
use crate::{
    code_lsp::{FoundPlace, PlaceList, SymbolRow, best_symbol, find_symbols, place, symbol_rows},
    lsp::{Lsp, NO_SERVER},
};

/// How long typing has to pause before the servers search.
const QUERY_DELAY: Duration = Duration::from_millis(150);
/// While a server starts, the file is asked about again after this.
const RETRY_DELAY: Duration = Duration::from_millis(1000);

/// What the servers told, for the rows to be drawn from.
#[derive(Default)]
pub(crate) struct Symbols {
    /// Of the file in front, once they are known.
    file: Option<Arc<Vec<SymbolRow>>>,
    asking: Option<Task<()>>,
    /// Of the folder, in the order of the hits.
    pub(crate) found: Vec<WorkspaceSymbol>,
    /// Given instead of a query.
    pub(crate) places: Option<Rc<PlaceList>>,
    /// What to say instead of rows.
    pub(crate) message: Option<String>,
}

impl Symbols {
    pub(crate) fn row(&self, at: usize) -> Option<&SymbolRow> {
        self.file.as_ref()?.get(at)
    }

    pub(crate) fn place(&self, at: usize) -> Option<&FoundPlace> {
        self.places.as_ref()?.places.get(at)
    }
}

/// Lists the places in the box, to be filtered by typing.
pub fn open_places(frame: &Entity<Frame>, places: Rc<PlaceList>, window: &mut Window, cx: &mut App) {
    let frame = frame.clone();
    window.defer(cx, move |window, cx| {
        show(frame, "", window, cx);
        let current = cx.try_global::<Current>().filter(|current| current.0 == window.window_handle());
        let Some(view) = current.and_then(|current| current.1.upgrade()) else { return };
        view.update(cx, |view, cx| {
            if view.dialog.is_none() {
                return;
            }
            let hint = format!("{} · 입력해서 거르기", places.title);
            view.input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
            view.symbols.places = Some(places);
            view.refresh(window, cx);
        });
    });
}

impl QuickOpen {
    /// The servers are being asked about the file in front.
    pub(crate) fn is_asking(&self) -> bool {
        self.symbols.asking.is_some()
    }

    pub(super) fn find_places(&mut self, query: &str, places: &PlaceList) {
        self.ranking = None;
        let texts: Vec<String> = places.places.iter().map(|found| format!("{} {}", found.path, found.text)).collect();
        let hit = |at: usize| Hit::new(Target::Place(at), "", Vec::new());
        let hits = if query.trim().is_empty() {
            (0..texts.len()).map(hit).collect()
        } else {
            // In their own order, so that those of a file stay together.
            let mut found: Vec<usize> =
                fuzzy::rank(query, texts.iter().map(String::as_str), usize::MAX).iter().map(|found| found.index).collect();
            found.sort_unstable();
            found.into_iter().map(hit).collect()
        };
        self.set_hits(hits);
    }

    /// The symbols of the file in front. They are asked for once, then only filtered.
    pub(super) fn find_file_symbols(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.ranking = None;
        self.symbols.message = None;
        if let Some(rows) = self.symbols.file.clone() {
            let found = find_symbols(query, &rows);
            self.selected = best_symbol(query, &rows, &found);
            let hit = |(at, matched): (usize, Vec<usize>)| Hit::new(Target::Symbol(at), &*rows[at].name, matched);
            self.set_hits(found.into_iter().map(hit).collect());
            self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
            return;
        }
        self.set_hits(Vec::new());
        let path = self.code.read(cx).front().filter(|doc| doc.is_file()).map(|doc| doc.path.clone());
        let (Some(folder), Some(path)) = (self.folder.clone(), path) else {
            self.symbols.message = Some("먼저 파일을 열어 주세요.".into());
            return;
        };
        let Some(lsp) = Lsp::global(cx) else {
            self.symbols.message = Some(NO_SERVER.into());
            return;
        };
        if !lsp.read(cx).capabilities(&folder, &path).document_symbols {
            let missing = lsp.read(cx).missing(&folder, &path);
            self.symbols.message = Some(missing.into());
            if missing != NO_SERVER {
                self.symbols.asking = Some(self.look_again(window, cx));
            }
            return;
        }
        if self.symbols.asking.is_some() {
            return;
        }
        let answer = lsp.update(cx, |lsp, cx| lsp.ask(&folder, &path, cx, |api, folder, path| api.document_symbols(folder, path)));
        self.symbols.asking = Some(cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.symbols.asking = None;
                match answer {
                    Ok(found) => {
                        this.symbols.file = Some(Arc::new(symbol_rows(&found.unwrap_or_default())));
                        if this.mode(cx) == Mode::Symbols {
                            this.refresh(window, cx);
                            if std::mem::take(&mut this.chosen_early) {
                                this.choose(this.selected, window, cx);
                            }
                        }
                    }
                    Err(err) => {
                        this.symbols.message = Some(err);
                        cx.notify();
                    }
                }
            });
        }));
    }

    /// Asks again a little later; the servers may be ready then.
    fn look_again(&self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(RETRY_DELAY).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.symbols.asking = None;
                if matches!(this.mode(cx), Mode::Symbols | Mode::FolderSymbols) && this.hits.is_empty() {
                    this.refresh(window, cx);
                }
            });
        })
    }

    /// Searches the symbols of the folder. The rows of an older query stay until then.
    pub(super) fn find_folder_symbols(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        self.symbols.message = None;
        self.symbols.asking = None;
        self.ranking = None;
        let nothing = |this: &mut Self, message: &str| {
            this.symbols.found.clear();
            this.symbols.message = Some(message.to_owned());
            this.set_hits(Vec::new());
        };
        if query.is_empty() {
            return nothing(self, "찾을 이름을 입력해 주세요");
        }
        let (Some(folder), Some(lsp)) = (self.folder.clone(), Lsp::global(cx)) else {
            return nothing(self, NO_SERVER);
        };
        if !lsp.read(cx).has_servers() {
            return nothing(self, "이 프로젝트에 쓸 언어 서버가 없어요. 확장 탭에서 설치할 수 있어요.");
        }
        self.ranking = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(QUERY_DELAY).await;
            let Some(asked) = lsp.update(cx, |lsp, _| lsp.workspace_symbols(&folder, &query)) else { return };
            let answer = asked.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let found = match answer {
                    Ok(Some(found)) => found,
                    Ok(None) => {
                        this.symbols.message = Some("이름을 찾아 줄 언어 서버가 아직 없어요. 코드 파일을 열면 시작해요.".into());
                        Vec::new()
                    }
                    Err(err) => {
                        this.symbols.message = Some(err);
                        Vec::new()
                    }
                };
                // Those outside of the folder can't be opened.
                let mut found: Vec<_> = found.into_iter().filter(|symbol| symbol.relative_path.is_some()).collect();
                let order = fuzzy::rank(&query, found.iter().map(|symbol| &*symbol.name), LIMIT * 4);
                let mut taken: Vec<Option<WorkspaceSymbol>> = found.drain(..).map(Some).collect();
                let mut hits = Vec::new();
                for ranked in order {
                    if let Some(symbol) = taken[ranked.index].take() {
                        hits.push(Hit::new(Target::FolderSymbol(hits.len()), &*symbol.name, ranked.indices));
                        found.push(symbol);
                    }
                }
                this.symbols.found = found;
                this.ranked(hits, window, cx);
            });
        }));
    }

    /// Where a chosen row of these modes leads.
    pub(super) fn chosen_place(&self, target: &Target, cx: &App) -> Option<(String, Option<Place>)> {
        match *target {
            Target::Place(at) => self.symbols.place(at).map(|found| (found.path.clone(), Some(found.place))),
            Target::Symbol(at) => {
                let front = self.code.read(cx).front()?.path.clone();
                Some((front, Some(self.symbols.row(at)?.place)))
            }
            Target::FolderSymbol(at) => {
                let symbol = self.symbols.found.get(at)?;
                Some((symbol.relative_path.clone()?, symbol.range.map(|range| place(range.start))))
            }
            _ => None,
        }
    }
}
