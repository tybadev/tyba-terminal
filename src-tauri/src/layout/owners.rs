//! Janela separada (item 21 da 2.2): cada janela é dona das suas sessões.
//!
//! **Inverte a decisão 5 da ADR de sessões no daemon** (a lateral lista todas
//! as sessões), por decisão do dono (2026-12-21). Este módulo é só o modelo:
//! quais janelas existem (id estável = o label do Tauri, nome, número) e de
//! qual janela é cada sessão. Quem usa é o [`super::windows::Windows`], sob o
//! mesmo lock.
//!
//! Regras (quadro `JanelaSeparada22`, Q1–Q7 aprovadas):
//! - nome padrão "Janela N", com o menor N livre; renomeável (Q3);
//! - sessão nova é da janela de onde veio; sem janela (CLI de fora, outro
//!   cliente do registro), da janela da vez; sem nenhuma, da primeira (Q7);
//! - sessão órfã (a janela dela não voltou) vai para a primeira janela (Q6);
//! - sem nada salvo (o upgrade), tudo fica na Janela 1, a `main` (Q6);
//! - fechar janela: as sessões dela vão para outra janela ou são encerradas
//!   (Q5); fechar a última não pergunta e ela volta com as suas.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::WorkspaceId;

/// O label da janela que o `tauri.conf.json` cria: a Janela 1 do upgrade.
pub const FIRST_WINDOW: &str = "main";

/// O teto do nome de uma janela, em caracteres.
pub const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowEntry {
    /// O label da janela no Tauri: estável entre execuções (é por ele que o
    /// `tauri-plugin-window-state` devolve posição e tamanho).
    pub id: String,
    pub name: String,
    /// O N de "Janela N" que ela ocupa, mesmo renomeada: a próxima janela
    /// nunca repete o número de uma aberta.
    pub number: u32,
}

/// O que vai para o SQLite (chave `layout.windows`): as janelas na ordem em
/// que abriram e o dono de cada sessão.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub windows: Vec<WindowEntry>,
    pub owners: BTreeMap<WorkspaceId, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OwnersError {
    #[error("janela não encontrada: {0}")]
    WindowNotFound(String),
    #[error("o nome da janela não pode ficar vazio")]
    EmptyName,
    #[error("o nome da janela passa de {MAX_NAME_CHARS} caracteres")]
    NameTooLong,
    #[error("sessão sem janela: {0}")]
    SessionNotFound(WorkspaceId),
}

/// O que fechar a janela pede (Q5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClosePlan {
    pub id: String,
    /// As sessões da janela, na ordem da lateral.
    pub sessions: Vec<WorkspaceId>,
    /// É a última janela aberta: fecha sem perguntar e volta com as suas.
    pub last: bool,
    /// Para onde as sessões podem ir ("Mover para a Janela N"); a primeira
    /// é a sugerida. Aqui, na ordem das janelas; o `LayoutManager` põe a
    /// última usada primeiro.
    pub targets: Vec<WindowEntry>,
}

impl ClosePlan {
    /// Fechar pergunta: há sessão e há outra janela para onde ir.
    pub fn asks(&self) -> bool {
        !self.last && !self.sessions.is_empty()
    }
}

/// A resposta do dono ao fechar uma janela com sessões (Q5). "Cancelar" não
/// chega ao core.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum CloseResolution {
    /// "Mover para a Janela N".
    Move { to: String },
    /// "Encerrar N sessões".
    Kill,
}

#[derive(Debug, Default)]
pub struct Owners {
    /// As janelas abertas, na ordem em que abriram: a primeira é a que
    /// recebe as órfãs.
    windows: Vec<WindowEntry>,
    owner: HashMap<WorkspaceId, String>,
    /// Mudou desde a última gravação.
    dirty: bool,
}

impl Owners {
    /// O estado de boot a partir do que foi salvo, com as sessões de agora.
    /// Sem nada salvo (o upgrade), a Janela 1 é a `main` e fica com tudo. A
    /// `main` sempre volta (o `tauri.conf.json` a cria): se ela não estava
    /// entre as salvas (fechada no Linux/Windows com outra aberta), a
    /// primeira salva volta nela, com nome e sessões.
    pub fn restore(saved: Option<Saved>, sessions: &[WorkspaceId]) -> Self {
        let mut me = Self::default();
        let saved = saved.unwrap_or_default();
        let mut seen = HashSet::new();
        let mut windows: Vec<WindowEntry> = saved
            .windows
            .into_iter()
            .filter(|w| !w.id.is_empty() && seen.insert(w.id.clone()))
            .collect();
        let mut owners = saved.owners;
        if !windows.is_empty() && !windows.iter().any(|w| w.id == FIRST_WINDOW) {
            let old = std::mem::replace(&mut windows[0].id, FIRST_WINDOW.to_string());
            for window in owners.values_mut() {
                if *window == old {
                    *window = FIRST_WINDOW.to_string();
                }
            }
        }
        me.windows = windows;
        // Número repetido ou zero (banco mexido à mão): renumera.
        let mut numbers = HashSet::new();
        for i in 0..me.windows.len() {
            let n = me.windows[i].number;
            if n == 0 || !numbers.insert(n) {
                let free = me.lowest_free_number();
                me.windows[i].number = free;
                numbers.insert(free);
            }
        }
        if me.windows.is_empty() {
            me.open(FIRST_WINDOW);
        }
        for (session, window) in owners {
            if me.is_open(&window) {
                me.owner.insert(session, window);
            }
        }
        me.sync(sessions, None);
        me.dirty = true;
        me
    }

    /// O que gravar.
    pub fn saved(&self) -> Saved {
        Saved {
            windows: self.windows.clone(),
            owners: self.owner.iter().map(|(s, w)| (*s, w.clone())).collect(),
        }
    }

    /// Mudou desde a última vez que perguntaram (gravar).
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    pub fn windows(&self) -> &[WindowEntry] {
        &self.windows
    }

    pub fn window(&self, id: &str) -> Option<&WindowEntry> {
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn is_open(&self, id: &str) -> bool {
        self.window(id).is_some()
    }

    /// A primeira janela: a que recebe as órfãs.
    pub fn first(&self) -> Option<&str> {
        self.windows.first().map(|w| w.id.as_str())
    }

    fn lowest_free_number(&self) -> u32 {
        let taken: HashSet<u32> = self.windows.iter().map(|w| w.number).collect();
        (1..).find(|n| !taken.contains(n)).unwrap_or(1)
    }

    /// A janela `id` abriu: ganha "Janela N" com o menor N livre. Abrir de
    /// novo uma que já está aberta não muda nada.
    pub fn open(&mut self, id: &str) -> &WindowEntry {
        if let Some(i) = self.windows.iter().position(|w| w.id == id) {
            return &self.windows[i];
        }
        let number = self.lowest_free_number();
        self.windows.push(WindowEntry {
            id: id.to_string(),
            name: default_name(number),
            number,
        });
        self.dirty = true;
        self.windows.last().expect("acabou de entrar")
    }

    /// Renomeia a janela. Nome em branco é recusado; o dono apaga para
    /// voltar ao padrão com [`Self::reset_name`].
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), OwnersError> {
        let name = name.trim();
        if name.is_empty() {
            return Err(OwnersError::EmptyName);
        }
        if name.chars().count() > MAX_NAME_CHARS {
            return Err(OwnersError::NameTooLong);
        }
        let window = self
            .windows
            .iter_mut()
            .find(|w| w.id == id)
            .ok_or_else(|| OwnersError::WindowNotFound(id.to_string()))?;
        if window.name != name {
            window.name = name.to_string();
            self.dirty = true;
        }
        Ok(())
    }

    /// Volta ao "Janela N" do número dela.
    pub fn reset_name(&mut self, id: &str) -> Result<(), OwnersError> {
        let number = self
            .window(id)
            .ok_or_else(|| OwnersError::WindowNotFound(id.to_string()))?
            .number;
        self.rename(id, &default_name(number))
    }

    pub fn owner_of(&self, session: WorkspaceId) -> Option<&str> {
        self.owner.get(&session).map(String::as_str)
    }

    /// O dono de cada sessão (a seção Agentes, global, mostra o nome).
    pub fn owners(&self) -> &HashMap<WorkspaceId, String> {
        &self.owner
    }

    /// As sessões da janela `id`, na ordem da lateral (`order`).
    pub fn sessions_of(&self, id: &str, order: &[WorkspaceId]) -> Vec<WorkspaceId> {
        order
            .iter()
            .filter(|s| self.owner_of(**s) == Some(id))
            .copied()
            .collect()
    }

    /// Acerta com as sessões de agora: a que sumiu sai; a que não tem dono
    /// (nova, ou órfã) vai para `home` se ela está aberta, senão para a
    /// primeira janela. Sem janela nenhuma, ninguém ganha dono.
    pub fn sync(&mut self, sessions: &[WorkspaceId], home: Option<&str>) {
        let alive: HashSet<WorkspaceId> = sessions.iter().copied().collect();
        let before = self.owner.len();
        self.owner.retain(|s, _| alive.contains(s));
        let mut changed = self.owner.len() != before;
        let target = home
            .filter(|h| self.is_open(h))
            .or_else(|| self.first())
            .map(str::to_string);
        if let Some(target) = target {
            for s in sessions {
                let orphan = self.owner.get(s).is_none_or(|w| !self.is_open(w));
                if orphan {
                    self.owner.insert(*s, target.clone());
                    changed = true;
                }
            }
        }
        self.dirty |= changed;
    }

    /// "Mover para janela" (Q4).
    pub fn move_session(&mut self, session: WorkspaceId, to: &str) -> Result<(), OwnersError> {
        if !self.is_open(to) {
            return Err(OwnersError::WindowNotFound(to.to_string()));
        }
        let owner = self
            .owner
            .get_mut(&session)
            .ok_or(OwnersError::SessionNotFound(session))?;
        if owner != to {
            *owner = to.to_string();
            self.dirty = true;
        }
        Ok(())
    }

    /// O que fechar a janela `id` pede (Q5).
    pub fn close_plan(&self, id: &str, order: &[WorkspaceId]) -> Result<ClosePlan, OwnersError> {
        if !self.is_open(id) {
            return Err(OwnersError::WindowNotFound(id.to_string()));
        }
        let targets: Vec<WindowEntry> = self
            .windows
            .iter()
            .filter(|w| w.id != id)
            .cloned()
            .collect();
        Ok(ClosePlan {
            id: id.to_string(),
            sessions: self.sessions_of(id, order),
            last: targets.is_empty(),
            targets,
        })
    }

    /// A janela `id` fechou: sai da lista, e as sessões dela vão para `to`
    /// (aberta e outra que não ela) ou, sem ela, para a primeira que sobrou.
    /// As que vão ser encerradas saem antes, quando somem do layout.
    pub fn close(&mut self, id: &str, to: Option<&str>) -> Result<(), OwnersError> {
        let at = self
            .windows
            .iter()
            .position(|w| w.id == id)
            .ok_or_else(|| OwnersError::WindowNotFound(id.to_string()))?;
        if let Some(to) = to {
            if to == id || !self.is_open(to) {
                return Err(OwnersError::WindowNotFound(to.to_string()));
            }
        }
        self.windows.remove(at);
        let heir = to.or_else(|| self.first()).map(str::to_string);
        match heir {
            Some(heir) => {
                for owner in self.owner.values_mut().filter(|w| *w == id) {
                    *owner = heir.clone();
                }
            }
            None => self.owner.retain(|_, w| w != id),
        }
        self.dirty = true;
        Ok(())
    }
}

pub fn default_name(number: u32) -> String {
    format!("Janela {number}")
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    fn ids(n: usize) -> Vec<WorkspaceId> {
        (0..n).map(|_| Uuid::new_v4()).collect()
    }

    #[test]
    fn names_take_the_lowest_free_number() {
        let mut o = Owners::default();
        assert_eq!(o.open("main").name, "Janela 1");
        assert_eq!(o.open("b").name, "Janela 2");
        assert_eq!(o.open("c").name, "Janela 3");
        o.close("b", None).unwrap();
        // O 2 ficou livre: a próxima o pega.
        assert_eq!(o.open("d").name, "Janela 2");
        assert_eq!(o.open("e").name, "Janela 4");
        // Abrir de novo não muda nada.
        assert_eq!(o.open("d").number, 2);
        assert_eq!(o.windows().len(), 4);
    }

    #[test]
    fn a_renamed_window_keeps_its_number() {
        let mut o = Owners::default();
        o.open("main");
        o.open("b");
        o.rename("b", "  Backend  ").unwrap();
        assert_eq!(o.window("b").unwrap().name, "Backend");
        // O 2 continua ocupado pela "Backend".
        assert_eq!(o.open("c").name, "Janela 3");
        assert_eq!(o.rename("b", "   "), Err(OwnersError::EmptyName));
        assert_eq!(
            o.rename("b", &"x".repeat(MAX_NAME_CHARS + 1)),
            Err(OwnersError::NameTooLong)
        );
        assert!(matches!(
            o.rename("nada", "x"),
            Err(OwnersError::WindowNotFound(_))
        ));
        o.reset_name("b").unwrap();
        assert_eq!(o.window("b").unwrap().name, "Janela 2");
    }

    /// Q6: o upgrade (nada salvo) põe tudo na Janela 1, a `main`.
    #[test]
    fn the_upgrade_puts_everything_in_the_first_window() {
        let s = ids(3);
        let o = Owners::restore(None, &s);
        assert_eq!(o.windows().len(), 1);
        assert_eq!(o.window(FIRST_WINDOW).unwrap().name, "Janela 1");
        assert_eq!(o.sessions_of(FIRST_WINDOW, &s), s);
    }

    /// Q6: cada janela volta com as suas, o nome dela; a órfã (dono que não
    /// voltou, ou sem dono) vai para a primeira.
    #[test]
    fn restore_brings_each_window_back_with_its_sessions() {
        let s = ids(4);
        let mut o = Owners::restore(None, &s);
        o.open("tyba-2");
        o.rename("tyba-2", "Backend").unwrap();
        o.move_session(s[1], "tyba-2").unwrap();
        o.move_session(s[2], "tyba-2").unwrap();
        let mut saved = o.saved();
        // Uma sessão de uma janela que não existe mais, e uma sem dono.
        saved.owners.insert(s[3], "tyba-sumiu".into());
        let fresh = Uuid::new_v4();
        let mut now = s.clone();
        now.push(fresh);
        let back = Owners::restore(Some(saved), &now);
        assert_eq!(back.windows().len(), 2);
        assert_eq!(back.window("tyba-2").unwrap().name, "Backend");
        assert_eq!(back.sessions_of("tyba-2", &now), vec![s[1], s[2]]);
        assert_eq!(
            back.sessions_of(FIRST_WINDOW, &now),
            vec![s[0], s[3], fresh]
        );
    }

    /// A `main` sempre volta: se não estava entre as salvas, a primeira
    /// salva volta nela.
    #[test]
    fn restore_without_main_reopens_the_first_saved_in_main() {
        let s = ids(2);
        let mut saved = Saved::default();
        saved.windows.push(WindowEntry {
            id: "tyba-a".into(),
            name: "Front".into(),
            number: 2,
        });
        saved.windows.push(WindowEntry {
            id: "tyba-b".into(),
            name: "Janela 3".into(),
            number: 3,
        });
        saved.owners.insert(s[0], "tyba-a".into());
        saved.owners.insert(s[1], "tyba-b".into());
        let o = Owners::restore(Some(saved), &s);
        assert_eq!(o.first(), Some(FIRST_WINDOW));
        assert_eq!(o.window(FIRST_WINDOW).unwrap().name, "Front");
        assert_eq!(o.sessions_of(FIRST_WINDOW, &s), vec![s[0]]);
        assert_eq!(o.sessions_of("tyba-b", &s), vec![s[1]]);
    }

    #[test]
    fn restore_repairs_repeated_numbers() {
        let mut saved = Saved::default();
        for id in ["main", "x"] {
            saved.windows.push(WindowEntry {
                id: id.into(),
                name: "Janela 1".into(),
                number: 1,
            });
        }
        let o = Owners::restore(Some(saved), &[]);
        let numbers: Vec<u32> = o.windows().iter().map(|w| w.number).collect();
        assert_eq!(numbers, vec![1, 2]);
    }

    #[test]
    fn a_new_session_goes_to_its_home_or_to_the_first() {
        let s = ids(3);
        let mut o = Owners::default();
        // Sem janela nenhuma, ninguém ganha dono.
        o.sync(&s[..1], Some("main"));
        assert_eq!(o.owner_of(s[0]), None);
        o.open("main");
        o.open("b");
        o.sync(&s[..1], Some("b"));
        assert_eq!(o.owner_of(s[0]), Some("b"));
        // Casa que não é janela aberta (a do splash): a primeira.
        o.sync(&s[..2], Some("splash"));
        assert_eq!(o.owner_of(s[1]), Some("main"));
        // A que já tem dono não muda com outra casa.
        o.sync(&s, Some("main"));
        assert_eq!(o.owner_of(s[0]), Some("b"));
        // A que some sai.
        o.sync(&s[1..], None);
        assert_eq!(o.owner_of(s[0]), None);
    }

    #[test]
    fn moving_a_session_changes_only_its_owner() {
        let s = ids(2);
        let mut o = Owners::restore(None, &s);
        o.open("b");
        o.take_dirty();
        o.move_session(s[0], "b").unwrap();
        assert!(o.take_dirty());
        assert_eq!(o.owner_of(s[0]), Some("b"));
        assert_eq!(o.owner_of(s[1]), Some(FIRST_WINDOW));
        // Para a mesma janela: nada muda.
        o.move_session(s[0], "b").unwrap();
        assert!(!o.take_dirty());
        assert!(matches!(
            o.move_session(s[0], "nada"),
            Err(OwnersError::WindowNotFound(_))
        ));
        let unknown = Uuid::new_v4();
        assert_eq!(
            o.move_session(unknown, "b"),
            Err(OwnersError::SessionNotFound(unknown))
        );
    }

    /// Q5: fechar a janela com sessão pergunta; a última não.
    #[test]
    fn the_close_plan_asks_only_with_sessions_and_another_window() {
        let s = ids(3);
        let mut o = Owners::restore(None, &s);
        o.open("b");
        o.open("c");
        o.move_session(s[1], "b").unwrap();
        o.move_session(s[2], "b").unwrap();
        let plan = o.close_plan("b", &s).unwrap();
        assert!(plan.asks());
        assert_eq!(plan.sessions, vec![s[1], s[2]]);
        let targets: Vec<&str> = plan.targets.iter().map(|w| w.id.as_str()).collect();
        assert_eq!(targets, vec![FIRST_WINDOW, "c"]);
        // Janela vazia fecha sem perguntar.
        assert!(!o.close_plan("c", &s).unwrap().asks());
        // A última fecha sem perguntar.
        let alone = Owners::restore(None, &s);
        let plan = alone.close_plan(FIRST_WINDOW, &s).unwrap();
        assert!(plan.last && !plan.asks());
        assert!(o.close_plan("nada", &s).is_err());
    }

    /// Q5: "Mover para a Janela N" leva todas; fechar sem destino leva à
    /// primeira que sobrou.
    #[test]
    fn closing_moves_the_sessions_to_the_chosen_window() {
        let s = ids(3);
        let mut o = Owners::restore(None, &s);
        o.open("b");
        o.open("c");
        o.move_session(s[1], "b").unwrap();
        o.move_session(s[2], "b").unwrap();
        o.close("b", Some("c")).unwrap();
        assert!(!o.is_open("b"));
        assert_eq!(o.sessions_of("c", &s), vec![s[1], s[2]]);
        // Sem destino: a primeira.
        o.close("c", None).unwrap();
        assert_eq!(o.sessions_of(FIRST_WINDOW, &s), s);
        // Destino inválido não fecha nada.
        o.open("d");
        assert!(o.close("d", Some("d")).is_err());
        assert!(o.close("d", Some("nada")).is_err());
        assert!(o.is_open("d"));
    }

    /// Q5: "Encerrar N sessões" — as sessões somem do layout (o kill) e a
    /// janela fecha; nada vai para outra.
    #[test]
    fn closing_after_killing_leaves_nothing_behind() {
        let s = ids(3);
        let mut o = Owners::restore(None, &s);
        o.open("b");
        o.move_session(s[1], "b").unwrap();
        o.move_session(s[2], "b").unwrap();
        // O kill fecha as duas; a janela fecha depois.
        o.sync(&s[..1], None);
        o.close("b", None).unwrap();
        assert_eq!(o.owners().len(), 1);
        assert_eq!(o.sessions_of(FIRST_WINDOW, &s), vec![s[0]]);
    }

    #[test]
    fn closing_the_only_window_forgets_its_sessions() {
        let s = ids(1);
        let mut o = Owners::restore(None, &s);
        o.close(FIRST_WINDOW, None).unwrap();
        assert!(o.windows().is_empty());
        assert!(o.owners().is_empty());
    }

    #[test]
    fn saved_round_trips_through_json() {
        let s = ids(2);
        let mut o = Owners::restore(None, &s);
        o.open("b");
        o.move_session(s[1], "b").unwrap();
        let json = serde_json::to_string(&o.saved()).unwrap();
        let back: Saved = serde_json::from_str(&json).unwrap();
        assert_eq!(back, o.saved());
        let resolution: CloseResolution =
            serde_json::from_str(r#"{"kind":"move","to":"b"}"#).unwrap();
        assert_eq!(resolution, CloseResolution::Move { to: "b".into() });
        let kill: CloseResolution = serde_json::from_str(r#"{"kind":"kill"}"#).unwrap();
        assert_eq!(kill, CloseResolution::Kill);
    }
}
