//! `tyba events`: o que muda no TYBA aberto, uma linha por mudança.
//!
//! O core EMPURRA pelo mesmo `control.sock` (mesma checagem de peer cred,
//! nenhuma porta nova): o [`Hub`] recebe cada mudança de layout
//! (`emit_layout`) e de sessão (`emit_status`) na hora em que ela acontece,
//! recalcula o mesmo `ls` redigido e manda a diferença a quem assina. Uma
//! mudança que vai e volta aparece duas vezes (o polling antigo a perdia).
//!
//! Protocolo, uma linha JSON por quadro, depois do pedido `{"op":"events"}`:
//! - o primeiro é `{"type":"snapshot","seq":0,"revision":R,"payload":
//!   {"through_seq":0,"listing":{…}}}` — o estado inteiro até o `seq` 0;
//! - cada mudança é `{"type":"pane_opened"|"pane_closed"|"agent","seq":N,
//!   "revision":R,"payload":<o evento>}`, com `seq` sem buraco por conexão e
//!   `revision` monotônica no app (sobe uma vez por lote de mudanças);
//! - o último pode ser `{"type":"closed","seq":N,"payload":{"reason":…}}`:
//!   `backlog` = o cliente não leu a tempo e a fila dele estourou
//!   ([`BACKLOG_BYTES`]); ele relê (conecta de novo e recebe outro snapshot).
//!
//! Só sai o que o `tyba ls` já mostra, já redigido ([`super::build_listing`]).

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};

use super::{AgentEntry, Listing, PaneEntry, WorkspaceEntry, EXIT_FAILURE, EXIT_OK};
use crate::layout::LayoutState;
use crate::session::{Session, SessionId};

/// Quanto cabe na fila de UMA conexão antes de fechá-la: o cliente que não
/// lê não segura memória do app.
pub const BACKLOG_BYTES: usize = 1024 * 1024;
/// Quantos `tyba events` ao mesmo tempo. Cada um prende uma das vagas do
/// socket ([`super::server`]); sobram vagas para `ls`, `run` e companhia.
pub const MAX_SUBSCRIBERS: usize = 8;

/// Uma linha do `tyba events --json`. Campos estáveis: só se acrescenta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    PaneOpened {
        pane: String,
        workspace: String,
        label: String,
        kind: String,
        agent: Option<AgentEntry>,
    },
    PaneClosed {
        pane: String,
    },
    /// O agente do pane mudou: apareceu, trocou de estado ou saiu (`null`).
    Agent {
        pane: String,
        agent: Option<AgentEntry>,
    },
}

/// O que mudou de `before` para `after`: fechados primeiro, depois abertos e
/// agentes na ordem da tela.
pub fn diff(before: &Listing, after: &Listing) -> Vec<Event> {
    let panes = |listing: &Listing| {
        listing
            .workspaces
            .iter()
            .flat_map(|ws| ws.panes.iter().map(move |p| (ws.id.clone(), p.clone())))
            .collect::<Vec<_>>()
    };
    let (old, new) = (panes(before), panes(after));
    let mut events: Vec<Event> = old
        .iter()
        .filter(|(_, p)| !new.iter().any(|(_, n)| n.id == p.id))
        .map(|(_, p)| Event::PaneClosed { pane: p.id.clone() })
        .collect();
    for (workspace, pane) in &new {
        match old.iter().find(|(_, o)| o.id == pane.id) {
            None => events.push(Event::PaneOpened {
                pane: pane.id.clone(),
                workspace: workspace.clone(),
                label: pane.label.clone(),
                kind: pane.kind.clone(),
                agent: pane.agent.clone(),
            }),
            Some((_, o)) if o.agent != pane.agent => events.push(Event::Agent {
                pane: pane.id.clone(),
                agent: pane.agent.clone(),
            }),
            Some(_) => {}
        }
    }
    events
}

pub fn render(event: &Event) -> String {
    let short = |id: &str| {
        let s: String = id.chars().filter(|c| *c != '-').collect();
        s[s.len().saturating_sub(8)..].to_string()
    };
    let agent = |a: &Option<AgentEntry>| match a {
        Some(a) => format!("{} · {}", a.name, super::state_label(a.state.as_deref())),
        None => "sem agente".into(),
    };
    match event {
        Event::PaneOpened {
            pane, label, kind, ..
        } => format!("abriu    {}  {label}  [{kind}]", short(pane)),
        Event::PaneClosed { pane } => format!("fechou   {}", short(pane)),
        Event::Agent { pane, agent: a } => format!("agente   {}  {}", short(pane), agent(a)),
    }
}

/// O evento sobre o `ls` que o cliente já tem: é assim que ele sabe o que
/// mudou quando precisa reler (fila estourada).
pub fn apply(listing: &mut Listing, event: &Event) {
    match event {
        Event::PaneClosed { pane } => {
            for ws in &mut listing.workspaces {
                ws.panes.retain(|p| &p.id != pane);
            }
        }
        Event::PaneOpened {
            pane,
            workspace,
            label,
            kind,
            agent,
        } => {
            let index = match listing.workspaces.iter().position(|w| &w.id == workspace) {
                Some(i) => i,
                None => {
                    listing.workspaces.push(WorkspaceEntry {
                        id: workspace.clone(),
                        name: String::new(),
                        active: false,
                        panes: Vec::new(),
                    });
                    listing.workspaces.len() - 1
                }
            };
            listing.workspaces[index].panes.push(PaneEntry {
                id: pane.clone(),
                position: 0,
                label: label.clone(),
                kind: kind.clone(),
                agent: agent.clone(),
            });
        }
        Event::Agent { pane, agent } => {
            for p in listing.workspaces.iter_mut().flat_map(|w| &mut w.panes) {
                if &p.id == pane {
                    p.agent = agent.clone();
                }
            }
        }
    }
}

fn event_type(event: &Event) -> &'static str {
    match event {
        Event::PaneOpened { .. } => "pane_opened",
        Event::PaneClosed { .. } => "pane_closed",
        Event::Agent { .. } => "agent",
    }
}

// ================================ o core ================================

/// Um quadro na fila de uma conexão, ainda sem `seq`: quem numera é quem
/// escreve, então quadro jogado fora (fila estourada) não abre buraco.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub kind: &'static str,
    pub revision: u64,
    /// JSON já pronto.
    pub payload: String,
}

impl Pending {
    pub fn line(&self, seq: u64) -> String {
        format!(
            r#"{{"type":"{}","seq":{seq},"revision":{},"payload":{}}}"#,
            self.kind, self.revision, self.payload
        )
    }
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Pending>,
    bytes: usize,
    overflow: bool,
}

/// A fila de uma conexão de `tyba events`.
pub struct Subscriber {
    queue: Mutex<Queue>,
    ready: Condvar,
    limit: usize,
}

impl Subscriber {
    fn push(&self, frame: Pending) {
        let mut q = self.queue.lock();
        if q.overflow {
            return;
        }
        if q.bytes + frame.payload.len() > self.limit {
            // Estourou: nada do que está na fila sai mais, só o aviso.
            q.frames.clear();
            q.bytes = 0;
            q.overflow = true;
        } else {
            q.bytes += frame.payload.len();
            q.frames.push_back(frame);
        }
        self.ready.notify_one();
    }

    /// Espera até `timeout` por quadros. O `bool` diz se a fila estourou:
    /// aí não vem quadro nenhum, e a conexão fecha.
    pub fn next_batch(&self, timeout: Duration) -> (Vec<Pending>, bool) {
        let mut q = self.queue.lock();
        if q.frames.is_empty() && !q.overflow {
            self.ready.wait_for(&mut q, timeout);
        }
        q.bytes = 0;
        (q.frames.drain(..).collect(), q.overflow)
    }
}

/// O `ls` do instante da assinatura e até onde ele vai.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// O último `seq` que o snapshot já inclui (0: é o primeiro quadro).
    pub through_seq: u64,
    pub listing: Listing,
}

fn layout_sessions(layout: &LayoutState) -> HashSet<SessionId> {
    let mut ids = Vec::new();
    for ws in &layout.workspaces {
        for tab in &ws.tabs {
            if let Some(root) = &tab.root {
                root.leaf_sessions(&mut ids);
            }
        }
    }
    ids.into_iter().collect()
}

struct Inner {
    revision: u64,
    layout: Option<LayoutState>,
    /// As sessões com pane no layout: só essas o hub guarda.
    panes: HashSet<SessionId>,
    /// A última versão de cada sessão na tela, como o `emit_status` mandou.
    sessions: HashMap<SessionId, Session>,
    listing: Listing,
    subscribers: Vec<Arc<Subscriber>>,
}

impl Inner {
    /// Novo layout. Sessão que o hub já tem NÃO é trocada pela lista que veio
    /// junto: a lista foi lida antes do lock, e um `emit_status` mais novo
    /// pode ter chegado no meio. Só entra quem faltava.
    fn set_layout(&mut self, layout: &LayoutState, sessions: Vec<Session>) {
        self.panes = layout_sessions(layout);
        for s in sessions {
            if self.panes.contains(&s.id) {
                self.sessions.entry(s.id).or_insert(s);
            }
        }
        let panes = &self.panes;
        self.sessions.retain(|id, _| panes.contains(id));
        self.layout = Some(layout.clone());
    }

    /// Recalcula o `ls` e manda a diferença a quem assina. Sem ninguém
    /// assinando não faz nada: a próxima assinatura recalcula.
    fn refresh(&mut self) {
        if self.subscribers.is_empty() {
            return;
        }
        let Some(layout) = &self.layout else {
            return;
        };
        let sessions: Vec<Session> = self.sessions.values().cloned().collect();
        let listing = super::build_listing(layout, &sessions);
        let events = diff(&self.listing, &listing);
        self.listing = listing;
        if events.is_empty() {
            return;
        }
        self.revision += 1;
        for event in &events {
            let Ok(payload) = serde_json::to_string(event) else {
                continue;
            };
            let frame = Pending {
                kind: event_type(event),
                revision: self.revision,
                payload,
            };
            for sub in &self.subscribers {
                sub.push(frame.clone());
            }
        }
    }
}

/// Quem junta as mudanças do core e as distribui às conexões de
/// `tyba events`. Um por app ([`hub`]); o teste monta o seu.
pub struct Hub {
    inner: Mutex<Inner>,
    backlog_bytes: usize,
}

impl Default for Hub {
    fn default() -> Self {
        Self::with_backlog(BACKLOG_BYTES)
    }
}

static HUB: LazyLock<Arc<Hub>> = LazyLock::new(|| Arc::new(Hub::default()));

/// O hub do app: o `emit_layout` e o `emit_status` avisam aqui.
pub fn hub() -> &'static Arc<Hub> {
    &HUB
}

impl Hub {
    pub fn with_backlog(backlog_bytes: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                revision: 0,
                layout: None,
                panes: HashSet::new(),
                sessions: HashMap::new(),
                listing: Listing {
                    workspaces: Vec::new(),
                },
                subscribers: Vec::new(),
            }),
            backlog_bytes,
        }
    }

    /// O layout mudou. `sessions` só é lida quando falta sessão no hub, e
    /// FORA do lock do hub: o `SessionManager` chama o `emit_status` com o
    /// lock dele na mão, e ler a lista com o nosso na mão inverteria a ordem.
    pub fn layout_changed(&self, layout: &LayoutState, sessions: impl FnOnce() -> Vec<Session>) {
        let missing = {
            let inner = self.inner.lock();
            layout_sessions(layout)
                .iter()
                .any(|id| !inner.sessions.contains_key(id))
        };
        let list = if missing { sessions() } else { Vec::new() };
        let mut inner = self.inner.lock();
        inner.set_layout(layout, list);
        inner.refresh();
    }

    /// Uma sessão mudou (status, agente observado, título): a cópia que o
    /// `emit_status` manda para a tela. Sessão fora da tela é ignorada; ela
    /// entra pelo layout quando ganhar um pane.
    pub fn session_changed(&self, session: &Session) {
        let mut inner = self.inner.lock();
        if !inner.panes.contains(&session.id) {
            return;
        }
        inner.sessions.insert(session.id, session.clone());
        inner.refresh();
    }

    /// Assina: o snapshot e a fila nascem juntos, sob o mesmo lock — nada que
    /// mudou depois do snapshot fica de fora, nada de antes vem de novo.
    /// `layout`/`sessions` são o estado lido agora (o hub pode não ter visto
    /// um `emit_layout` desde o boot). Devolve a fila, a `revision` e o
    /// snapshot.
    pub fn subscribe(
        &self,
        layout: &LayoutState,
        sessions: Vec<Session>,
    ) -> Result<(Arc<Subscriber>, u64, Snapshot), &'static str> {
        let mut inner = self.inner.lock();
        if inner.subscribers.len() >= MAX_SUBSCRIBERS {
            return Err("muitos `tyba events` abertos; feche algum e tente de novo");
        }
        inner.set_layout(layout, sessions);
        if inner.subscribers.is_empty() {
            // Sem assinante o `refresh` não roda: o `ls` guardado pode estar
            // velho. Recalcula; a `revision` sobe se algo mudou.
            if let Some(layout) = &inner.layout {
                let sessions: Vec<Session> = inner.sessions.values().cloned().collect();
                let listing = super::build_listing(layout, &sessions);
                if listing != inner.listing {
                    inner.revision += 1;
                    inner.listing = listing;
                }
            }
        } else {
            // Quem já assina recebe o que o hub ainda não tinha visto.
            inner.refresh();
        }
        let sub = Arc::new(Subscriber {
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
            limit: self.backlog_bytes,
        });
        inner.subscribers.push(sub.clone());
        let snapshot = Snapshot {
            through_seq: 0,
            listing: inner.listing.clone(),
        };
        Ok((sub, inner.revision, snapshot))
    }

    pub fn unsubscribe(&self, sub: &Arc<Subscriber>) {
        self.inner
            .lock()
            .subscribers
            .retain(|s| !Arc::ptr_eq(s, sub));
    }

    #[cfg(test)]
    pub(crate) fn subscriber_count(&self) -> usize {
        self.inner.lock().subscribers.len()
    }
}

// =============================== o cliente ===============================

/// Um quadro como chega à CLI.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
#[derive(Debug, Clone, Deserialize)]
struct Frame {
    #[serde(rename = "type")]
    kind: String,
    seq: u64,
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    payload: serde_json::Value,
}

/// A linha que o `tyba events` imprime: o texto de sempre, ou o evento em
/// JSON com `seq` e `revision` acrescentados (sem `seq` quando a linha veio
/// de reler o estado depois de uma fila estourada).
pub fn line_of(event: &Event, json: bool, seq: Option<u64>, revision: u64) -> String {
    if !json {
        return render(event);
    }
    let mut value = serde_json::to_value(event).unwrap_or_default();
    if let Some(object) = value.as_object_mut() {
        if let Some(seq) = seq {
            object.insert("seq".into(), seq.into());
        }
        object.insert("revision".into(), revision.into());
    }
    value.to_string()
}

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
enum Ended {
    /// A fila estourou: reler.
    Reread,
    Exit(i32),
}

/// Roda até o app fechar (sai com 4) ou a saída fechar (`| head`: sai com 0).
pub fn watch(socket: &Path, json: bool, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let mut known: Option<Listing> = None;
    loop {
        match watch_once(socket, json, &mut known, out, err) {
            Ended::Reread => {
                let _ = writeln!(err, "tyba: a fila de eventos encheu; relendo o estado");
            }
            Ended::Exit(code) => return code,
        }
    }
}

fn fail(err: &mut impl Write, code: i32, message: &str) -> Ended {
    let _ = writeln!(err, "tyba: {message}");
    Ended::Exit(code)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn watch_once(
    socket: &Path,
    json: bool,
    known: &mut Option<Listing>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Ended {
    use std::io::{BufRead, BufReader, Read};

    let request = super::ControlRequest {
        v: super::PROTOCOL_VERSION,
        op: "events".into(),
        ..Default::default()
    };
    let stream = match super::open_request(socket, &request, None) {
        Ok(stream) => stream,
        Err((code, message)) => return fail(err, code, &message),
    };
    // Sem teto de tempo (o app pode passar horas sem mudar); com teto de
    // tamanho por linha, como o resto da CLI.
    let mut reader = BufReader::new(stream);
    let mut read_line = |line: &mut String| {
        line.clear();
        (&mut reader)
            .take(super::MAX_RESPONSE_BYTES)
            .read_line(line)
    };
    let mut line = String::new();
    if !matches!(read_line(&mut line), Ok(n) if n > 0) {
        return fail(err, EXIT_FAILURE, "o TYBA fechou a conexão sem responder");
    }
    let first: serde_json::Value = match serde_json::from_str(line.trim_end()) {
        Ok(v) => v,
        Err(e) => {
            return fail(
                err,
                EXIT_FAILURE,
                &format!("resposta inválida do TYBA: {e}"),
            )
        }
    };
    if first.get("ok").is_some() {
        // Recusa do app (versão, vagas): uma resposta comum, não um quadro.
        let response: super::ControlResponse = match serde_json::from_value(first) {
            Ok(r) => r,
            Err(e) => {
                return fail(
                    err,
                    EXIT_FAILURE,
                    &format!("resposta inválida do TYBA: {e}"),
                )
            }
        };
        let message = response
            .error
            .unwrap_or_else(|| "o TYBA recusou o pedido".into());
        return fail(err, response.code.unwrap_or(EXIT_FAILURE), &message);
    }
    let (snapshot, revision) = match serde_json::from_value::<Frame>(first) {
        Ok(f) if f.kind == "snapshot" && f.seq == 0 => {
            match serde_json::from_value::<Snapshot>(f.payload) {
                Ok(s) => (s, f.revision),
                Err(e) => {
                    return fail(
                        err,
                        EXIT_FAILURE,
                        &format!("resposta inválida do TYBA: {e}"),
                    )
                }
            }
        }
        _ => return fail(err, EXIT_FAILURE, "o TYBA não começou pelo estado"),
    };
    let write = |out: &mut dyn Write, event: &Event, seq: Option<u64>, revision: u64| {
        writeln!(out, "{}", line_of(event, json, seq, revision)).and_then(|_| out.flush())
    };
    match known.take() {
        // Relendo: o que mudou enquanto a fila estava cheia sai como diferença.
        Some(old) => {
            for event in diff(&old, &snapshot.listing) {
                if write(out, &event, None, revision).is_err() {
                    return Ended::Exit(EXIT_OK);
                }
            }
        }
        // No stderr: o stdout do `--json` fica só com eventos. Sem isto o
        // bloco parece travado até a primeira mudança.
        None => {
            let _ = writeln!(err, "observando o TYBA… (Ctrl-C para sair)");
        }
    }
    let listing = known.insert(snapshot.listing);
    let mut last_seq = snapshot.through_seq;
    loop {
        if !matches!(read_line(&mut line), Ok(n) if n > 0) {
            return fail(err, super::EXIT_NOT_RUNNING, "o TYBA fechou");
        }
        let frame: Frame = match serde_json::from_str(line.trim_end()) {
            Ok(f) => f,
            Err(e) => return fail(err, EXIT_FAILURE, &format!("evento inválido do TYBA: {e}")),
        };
        if frame.seq != last_seq + 1 {
            return fail(err, EXIT_FAILURE, "evento fora de ordem; rode de novo");
        }
        last_seq = frame.seq;
        if frame.kind == "closed" {
            return match frame.payload.get("reason").and_then(|r| r.as_str()) {
                Some("backlog") => Ended::Reread,
                _ => fail(err, super::EXIT_NOT_RUNNING, "o TYBA fechou"),
            };
        }
        // Tipo que um app mais novo inventou: pula, não derruba o fluxo.
        let Ok(event) = serde_json::from_value::<Event>(frame.payload) else {
            continue;
        };
        apply(listing, &event);
        if write(out, &event, Some(frame.seq), frame.revision).is_err() {
            return Ended::Exit(EXIT_OK);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn watch_once(
    _socket: &Path,
    _json: bool,
    _known: &mut Option<Listing>,
    _out: &mut impl Write,
    err: &mut impl Write,
) -> Ended {
    fail(
        err,
        EXIT_FAILURE,
        "a CLI do TYBA ainda não existe neste sistema (só Linux e macOS)",
    )
}
