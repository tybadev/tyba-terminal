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
//! - cada mudança é `{"type":"pane_opened"|"pane_closed"|"pane_moved"|"agent","seq":N,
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

use super::{AgentEntry, Listing, PaneEntry, WorkspaceEntry, EXIT_FAILURE};
use crate::layout::LayoutState;
use crate::session::{Session, SessionId};

/// Quanto cabe na fila de UMA conexão antes de fechá-la: o cliente que não
/// lê não segura memória do app.
pub const BACKLOG_BYTES: usize = 1024 * 1024;
/// O `reason` do `closed` quando o aparelho do `events -S` some (S6b).
pub const REMOTE_LOST: &str = "host_lost";
/// Quantos `tyba events` ao mesmo tempo. Cada um prende uma das vagas do
/// socket ([`super::server`]); sobram vagas para `ls`, `run` e companhia.
pub const MAX_SUBSCRIBERS: usize = 8;
/// Quantas sessões sem pane o hub lembra (a última cópia de cada), para o
/// pane que nasce logo depois não sair com status velho.
const MAX_UNPLACED: usize = 256;

/// Uma linha do `tyba events --json`. Campos estáveis: só se acrescenta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    PaneOpened {
        pane: String,
        /// A sessão (id) onde o pane abriu.
        #[serde(default)]
        session: String,
        /// Obsoleto: o mesmo que `session`.
        workspace: String,
        label: String,
        kind: String,
        agent: Option<AgentEntry>,
    },
    PaneClosed {
        pane: String,
    },
    /// O pane trocou de sessão ou de lugar na ordem da tela (zoom não
    /// conta: não muda a ordem). `after` é o pane logo antes dele na
    /// sessão (`null` = o primeiro); `position` é a do `ls` depois da
    /// mudança. Sai o mínimo que explica a ordem nova: numa troca de dois
    /// panes vizinhos, um evento só basta.
    PaneMoved {
        pane: String,
        /// A sessão (id) onde o pane ficou.
        #[serde(default)]
        session: String,
        /// Obsoleto: o mesmo que `session`.
        workspace: String,
        after: Option<String>,
        position: usize,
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
    let moved = moved(&old, &new);
    for (i, (workspace, pane)) in new.iter().enumerate() {
        let Some((_, o)) = old.iter().find(|(_, o)| o.id == pane.id) else {
            events.push(Event::PaneOpened {
                pane: pane.id.clone(),
                session: workspace.clone(),
                workspace: workspace.clone(),
                label: pane.label.clone(),
                kind: pane.kind.clone(),
                agent: pane.agent.clone(),
            });
            continue;
        };
        if moved.contains(&pane.id) {
            let after = i
                .checked_sub(1)
                .map(|j| &new[j])
                .filter(|(w, _)| w == workspace)
                .map(|(_, p)| p.id.clone());
            events.push(Event::PaneMoved {
                pane: pane.id.clone(),
                session: workspace.clone(),
                workspace: workspace.clone(),
                after,
                position: pane.position,
            });
        }
        if o.agent != pane.agent {
            events.push(Event::Agent {
                pane: pane.id.clone(),
                agent: pane.agent.clone(),
            });
        }
    }
    events
}

/// Os panes que estão nos dois lados e mudaram de lugar: os que trocaram de
/// workspace e, dos outros, os que ficam fora da maior sequência que manteve
/// a ordem antiga — o mínimo de movimentos que leva de uma ordem à outra.
fn moved(old: &[(String, PaneEntry)], new: &[(String, PaneEntry)]) -> HashSet<String> {
    let mut out = HashSet::new();
    // Índice antigo de cada pane que sobreviveu sem trocar de workspace, na
    // ordem nova.
    let mut kept: Vec<(usize, &str)> = Vec::new();
    for (workspace, pane) in new {
        match old.iter().position(|(_, o)| o.id == pane.id) {
            Some(i) if &old[i].0 == workspace => kept.push((i, &pane.id)),
            Some(_) => {
                out.insert(pane.id.clone());
            }
            None => {}
        }
    }
    // Maior subsequência crescente dos índices antigos (O(n log n)).
    let mut tails: Vec<usize> = Vec::new(); // posição em `kept` do fim de cada tamanho
    let mut prev: Vec<Option<usize>> = vec![None; kept.len()];
    for k in 0..kept.len() {
        let at = tails.partition_point(|&t| kept[t].0 < kept[k].0);
        prev[k] = at.checked_sub(1).map(|a| tails[a]);
        if at == tails.len() {
            tails.push(k);
        } else {
            tails[at] = k;
        }
    }
    let mut stay = vec![false; kept.len()];
    let mut cur = tails.last().copied();
    while let Some(k) = cur {
        stay[k] = true;
        cur = prev[k];
    }
    for (k, (_, id)) in kept.iter().enumerate() {
        if !stay[k] {
            out.insert((*id).to_string());
        }
    }
    out
}

pub fn render(event: &Event) -> String {
    let short = |id: &str| {
        let s: String = id.chars().filter(|c| *c != '-').collect();
        s[s.len().saturating_sub(8)..].to_string()
    };
    let agent = |a: &Option<AgentEntry>| match a {
        Some(a) => format!("{} · {}", a.name, super::state_label(a.state.as_deref())),
        None => "no agent".into(),
    };
    match event {
        Event::PaneOpened {
            pane, label, kind, ..
        } => format!("opened   {}  {label}  [{kind}]", short(pane)),
        Event::PaneClosed { pane } => format!("closed   {}", short(pane)),
        Event::PaneMoved { pane, position, .. } => {
            format!("moved    {}  → position {position}", short(pane))
        }
        Event::Agent { pane, agent: a } => format!("agent    {}  {}", short(pane), agent(a)),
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
            ..
        } => {
            let index = match listing.workspaces.iter().position(|w| &w.id == workspace) {
                Some(i) => i,
                None => {
                    listing.workspaces.push(WorkspaceEntry {
                        id: workspace.clone(),
                        ..Default::default()
                    });
                    listing.workspaces.len() - 1
                }
            };
            listing.workspaces[index].panes.push(PaneEntry {
                id: pane.clone(),
                position: 0,
                tab: String::new(),
                label: label.clone(),
                kind: kind.clone(),
                agent: agent.clone(),
            });
        }
        Event::PaneMoved {
            pane,
            workspace,
            after,
            position,
            ..
        } => {
            let mut entry = None;
            for ws in &mut listing.workspaces {
                if let Some(i) = ws.panes.iter().position(|p| &p.id == pane) {
                    entry = Some(ws.panes.remove(i));
                }
            }
            let Some(mut entry) = entry else { return };
            entry.position = *position;
            let index = match listing.workspaces.iter().position(|w| &w.id == workspace) {
                Some(i) => i,
                None => {
                    listing.workspaces.push(WorkspaceEntry {
                        id: workspace.clone(),
                        ..Default::default()
                    });
                    listing.workspaces.len() - 1
                }
            };
            let panes = &mut listing.workspaces[index].panes;
            let at = after
                .as_ref()
                .and_then(|a| panes.iter().position(|p| &p.id == a))
                .map_or(0, |i| i + 1);
            panes.insert(at, entry);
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

pub fn event_type(event: &Event) -> &'static str {
    match event {
        Event::PaneOpened { .. } => "pane_opened",
        Event::PaneClosed { .. } => "pane_closed",
        Event::PaneMoved { .. } => "pane_moved",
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
    /// Com `-S` (S6b): o aparelho de onde vêm os eventos, como o app o
    /// resolveu. A CLI só aceita o `events -S` com ele: um app anterior
    /// ignora o `server` e mandaria os eventos desta máquina.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<super::HostRef>,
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
    /// A geração do layout guardado (`LayoutManager::versioned_state`): um
    /// layout mais velho, lido antes de outro que já chegou, é descartado.
    layout_generation: Option<u64>,
    /// As sessões com pane no layout.
    panes: HashSet<SessionId>,
    /// A última versão de cada sessão na tela, como o `emit_status` mandou.
    sessions: HashMap<SessionId, Session>,
    /// A última versão de sessão que ainda não tem pane, com a ordem de
    /// chegada (para descartar a mais velha acima de [`MAX_UNPLACED`]).
    unplaced: HashMap<SessionId, (u64, Session)>,
    unplaced_seq: u64,
    listing: Listing,
    subscribers: Vec<Arc<Subscriber>>,
}

impl Inner {
    /// Novo layout, se não for mais velho que o guardado. Sessão que o hub já
    /// tem NÃO é trocada pela lista que veio junto (lida antes do lock; um
    /// `emit_status` mais novo pode ter chegado no meio). Quem faltava entra
    /// pela última cópia do `emit_status`, se houver, senão pela lista.
    fn set_layout(&mut self, generation: u64, layout: &LayoutState, sessions: Vec<Session>) {
        if self
            .layout_generation
            .is_some_and(|known| generation < known)
        {
            return;
        }
        self.layout_generation = Some(generation);
        self.panes = layout_sessions(layout);
        let mut listed: HashMap<SessionId, Session> =
            sessions.into_iter().map(|s| (s.id, s)).collect();
        for id in &self.panes {
            if self.sessions.contains_key(id) {
                continue;
            }
            let latest = self
                .unplaced
                .remove(id)
                .map(|(_, s)| s)
                .or_else(|| listed.remove(id));
            if let Some(session) = latest {
                self.sessions.insert(*id, session);
            }
        }
        let panes = &self.panes;
        self.sessions.retain(|id, _| panes.contains(id));
        self.layout = Some(layout.clone());
    }

    fn remember_unplaced(&mut self, session: &Session) {
        self.unplaced_seq += 1;
        self.unplaced
            .insert(session.id, (self.unplaced_seq, session.clone()));
        if self.unplaced.len() > MAX_UNPLACED {
            if let Some(oldest) = self
                .unplaced
                .iter()
                .min_by_key(|(_, (seq, _))| *seq)
                .map(|(id, _)| *id)
            {
                self.unplaced.remove(&oldest);
            }
        }
    }

    /// Recalcula o `ls` e manda a diferença a quem assina. Sem ninguém
    /// assinando não faz nada: a próxima assinatura recalcula.
    fn refresh(&mut self) {
        if !self.subscribers.is_empty() {
            self.recompute();
        }
    }

    /// O `ls` mudou (até só um rótulo ou o workspace ativo): a `revision`
    /// sobe. O que vira evento sai para quem assina, nessa revisão.
    fn recompute(&mut self) {
        let Some(layout) = &self.layout else {
            return;
        };
        let sessions: Vec<Session> = self.sessions.values().cloned().collect();
        let listing = super::build_listing(layout, &sessions);
        if listing == self.listing {
            return;
        }
        let events = diff(&self.listing, &listing);
        self.listing = listing;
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
                layout_generation: None,
                panes: HashSet::new(),
                sessions: HashMap::new(),
                unplaced: HashMap::new(),
                unplaced_seq: 0,
                listing: Listing {
                    workspaces: Vec::new(),
                },
                subscribers: Vec::new(),
            }),
            backlog_bytes,
        }
    }

    /// O layout mudou; `generation` é a de `LayoutManager::versioned_state`.
    /// `sessions` só é lida quando falta sessão no hub, e FORA do lock do
    /// hub: o `SessionManager` chama o `emit_status` com o lock dele na mão,
    /// e ler a lista com o nosso na mão inverteria a ordem.
    pub fn layout_changed(
        &self,
        generation: u64,
        layout: &LayoutState,
        sessions: impl FnOnce() -> Vec<Session>,
    ) {
        let missing = {
            let inner = self.inner.lock();
            layout_sessions(layout)
                .iter()
                .any(|id| !inner.sessions.contains_key(id))
        };
        let list = if missing { sessions() } else { Vec::new() };
        let mut inner = self.inner.lock();
        inner.set_layout(generation, layout, list);
        inner.refresh();
    }

    /// Uma sessão mudou (status, agente observado, título): a cópia que o
    /// `emit_status` manda para a tela. Sessão ainda sem pane fica guardada
    /// à parte e entra pelo layout quando ganhar um.
    pub fn session_changed(&self, session: &Session) {
        let mut inner = self.inner.lock();
        if !inner.panes.contains(&session.id) {
            inner.remember_unplaced(session);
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
        generation: u64,
        layout: &LayoutState,
        sessions: Vec<Session>,
    ) -> Result<(Arc<Subscriber>, u64, Snapshot), &'static str> {
        let mut inner = self.inner.lock();
        if inner.subscribers.len() >= MAX_SUBSCRIBERS {
            return Err("too many `tyba events` open; close one and try again");
        }
        // Layout mais velho que o do hub (um `emit_layout` chegou entre a
        // leitura e o lock) é descartado aqui dentro.
        inner.set_layout(generation, layout, sessions);
        // Sem assinante o `refresh` não roda e o `ls` guardado pode estar
        // velho; com assinante, quem já assina recebe o que faltava.
        inner.recompute();
        let sub = Arc::new(Subscriber {
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
            limit: self.backlog_bytes,
        });
        inner.subscribers.push(sub.clone());
        let snapshot = Snapshot {
            through_seq: 0,
            listing: inner.listing.clone(),
            host: None,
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
/// Com `server` (`-S`, S6b), os eventos são os do aparelho pareado, que o
/// app relê pelo tailnet; o primeiro quadro tem de dizer de que aparelho.
pub fn watch(
    socket: &Path,
    json: bool,
    server: Option<&str>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let mut known: Option<Listing> = None;
    loop {
        match watch_once(socket, json, server, &mut known, out, err) {
            Ended::Reread => {
                let _ = writeln!(err, "tyba: the event queue filled up; rereading the state");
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
    server: Option<&str>,
    known: &mut Option<Listing>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> Ended {
    use std::io::{BufRead, BufReader, Read};

    let request = super::ControlRequest {
        v: super::PROTOCOL_VERSION,
        op: "events".into(),
        server: server.map(String::from),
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
        return fail(
            err,
            EXIT_FAILURE,
            "TYBA closed the connection without answering",
        );
    }
    let first: serde_json::Value = match serde_json::from_str(line.trim_end()) {
        Ok(v) => v,
        Err(e) => {
            return fail(
                err,
                EXIT_FAILURE,
                &format!("invalid response from TYBA: {e}"),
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
                    &format!("invalid response from TYBA: {e}"),
                )
            }
        };
        let message = response
            .error
            .unwrap_or_else(|| "TYBA refused the request".into());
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
                        &format!("invalid response from TYBA: {e}"),
                    )
                }
            }
        }
        _ => return fail(err, EXIT_FAILURE, "TYBA did not start with the state"),
    };
    // Com `-S`, a origem vem do primeiro quadro: sem ela, quem respondeu é
    // um app anterior à S6b, e os eventos seriam os desta máquina.
    let host = match (server, &snapshot.host) {
        (Some(_), None) => return fail(err, EXIT_FAILURE, super::SERVER_UNSUPPORTED),
        (_, host) => host.clone(),
    };
    let write = |out: &mut dyn Write, event: &Event, seq: Option<u64>, revision: u64| {
        writeln!(out, "{}", line_of(event, json, seq, revision)).and_then(|_| out.flush())
    };
    match known.take() {
        // Relendo: o que mudou enquanto a fila estava cheia sai como diferença.
        Some(old) => {
            for event in diff(&old, &snapshot.listing) {
                if write(out, &event, None, revision).is_err() {
                    return Ended::Exit(super::EXIT_OK);
                }
            }
        }
        // No stderr: o stdout do `--json` fica só com eventos. Sem isto o
        // bloco parece travado até a primeira mudança.
        None => {
            let _ = writeln!(err, "watching TYBA… (Ctrl-C to stop)");
        }
    }
    let listing = known.insert(snapshot.listing);
    let mut last_seq = snapshot.through_seq;
    loop {
        if !matches!(read_line(&mut line), Ok(n) if n > 0) {
            return fail(err, super::EXIT_NOT_RUNNING, "TYBA closed");
        }
        let frame: Frame = match serde_json::from_str(line.trim_end()) {
            Ok(f) => f,
            Err(e) => return fail(err, EXIT_FAILURE, &format!("invalid event from TYBA: {e}")),
        };
        if frame.seq != last_seq + 1 {
            return fail(err, EXIT_FAILURE, "event out of order; run again");
        }
        last_seq = frame.seq;
        if frame.kind == "closed" {
            return match frame.payload.get("reason").and_then(|r| r.as_str()) {
                Some("backlog") => Ended::Reread,
                // O aparelho do `-S` parou de responder (S6b).
                Some(REMOTE_LOST) => {
                    let name = host
                        .as_ref()
                        .map(|h| h.name.clone().unwrap_or_else(|| h.id.clone()))
                        .unwrap_or_default();
                    fail(
                        err,
                        EXIT_FAILURE,
                        &format!("lost the connection to {}", super::printable(&name)),
                    )
                }
                _ => fail(err, super::EXIT_NOT_RUNNING, "TYBA closed"),
            };
        }
        // Tipo que um app mais novo inventou: pula, não derruba o fluxo.
        let Ok(event) = serde_json::from_value::<Event>(frame.payload) else {
            continue;
        };
        apply(listing, &event);
        if write(out, &event, Some(frame.seq), frame.revision).is_err() {
            return Ended::Exit(super::EXIT_OK);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn watch_once(
    _socket: &Path,
    _json: bool,
    _server: Option<&str>,
    _known: &mut Option<Listing>,
    _out: &mut impl Write,
    err: &mut impl Write,
) -> Ended {
    fail(
        err,
        EXIT_FAILURE,
        "the TYBA CLI is not available on this system yet (Linux and macOS only)",
    )
}
