//! A árvore de panes de uma aba: folhas (um PTY cada) e splits binários.
//! Operações puras, portadas do `PaneNode` do app (`src/layout/mod.rs`) com o
//! mesmo comportamento: split meio a meio, fileira repartida por igual ao
//! dividir e ao fechar, ratio sempre entre [`MIN_RATIO`] e [`MAX_RATIO`].

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{PaneId, PtyId};

pub const MIN_RATIO: f64 = 0.1;
pub const MAX_RATIO: f64 = 0.9;
/// Teto de níveis da árvore (folha sozinha = 1). O `serde_json` lê com
/// limite de recursão 128; sem teto na escrita, um laço de splits gravaria
/// um arquivo que nunca mais abre.
pub const MAX_PANE_DEPTH: usize = 32;

/// Ratio vindo de fora para dentro da faixa; NaN e infinito viram 0.5.
fn clamp_ratio(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(MIN_RATIO, MAX_RATIO)
    } else {
        0.5
    }
}

/// `ratio: null` (o que o `serde_json` grava para NaN) lê como 0.5, como o
/// `row.ratio.unwrap_or(0.5)` do app.
fn ratio_or_half<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.unwrap_or(0.5))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SplitKind {
    H,
    V,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum PaneNode {
    Leaf {
        id: PaneId,
        pty: PtyId,
    },
    Split {
        id: PaneId,
        split: SplitKind,
        #[serde(deserialize_with = "ratio_or_half")]
        ratio: f64,
        first: Box<PaneNode>,
        second: Box<PaneNode>,
    },
}

impl PaneNode {
    pub fn leaf(pty: PtyId) -> Self {
        PaneNode::Leaf {
            id: Uuid::new_v4(),
            pty,
        }
    }

    pub fn id(&self) -> PaneId {
        match self {
            PaneNode::Leaf { id, .. } | PaneNode::Split { id, .. } => *id,
        }
    }

    pub fn first_leaf(&self) -> PaneId {
        match self {
            PaneNode::Leaf { id, .. } => *id,
            PaneNode::Split { first, .. } => first.first_leaf(),
        }
    }

    pub fn contains(&self, pane: PaneId) -> bool {
        match self {
            PaneNode::Leaf { id, .. } => *id == pane,
            PaneNode::Split {
                id, first, second, ..
            } => *id == pane || first.contains(pane) || second.contains(pane),
        }
    }

    /// Níveis da árvore: folha sozinha = 1.
    pub fn depth(&self) -> usize {
        match self {
            PaneNode::Leaf { .. } => 1,
            PaneNode::Split { first, second, .. } => 1 + first.depth().max(second.depth()),
        }
    }

    /// Em que nível está a folha `pane` (a raiz é o nível 1).
    pub fn leaf_depth(&self, pane: PaneId) -> Option<usize> {
        match self {
            PaneNode::Leaf { id, .. } => (*id == pane).then_some(1),
            PaneNode::Split { first, second, .. } => first
                .leaf_depth(pane)
                .or_else(|| second.leaf_depth(pane))
                .map(|d| d + 1),
        }
    }

    /// A mesma árvore sem olhar os ratios: os mesmos panes, PTYs e
    /// direções. Arrastar um divisor não muda a forma.
    pub fn same_shape(&self, other: &PaneNode) -> bool {
        match (self, other) {
            (PaneNode::Leaf { id: a, pty: p }, PaneNode::Leaf { id: b, pty: q }) => {
                a == b && p == q
            }
            (
                PaneNode::Split {
                    id: a,
                    split: k,
                    first: f1,
                    second: s1,
                    ..
                },
                PaneNode::Split {
                    id: b,
                    split: l,
                    first: f2,
                    second: s2,
                    ..
                },
            ) => a == b && k == l && f1.same_shape(f2) && s1.same_shape(s2),
            _ => false,
        }
    }

    pub fn is_leaf(&self, pane: PaneId) -> bool {
        self.leaf_pty(pane).is_some()
    }

    pub fn find_leaf_by_pty(&self, pty: PtyId) -> Option<PaneId> {
        match self {
            PaneNode::Leaf { id, pty: p } if *p == pty => Some(*id),
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => first
                .find_leaf_by_pty(pty)
                .or_else(|| second.find_leaf_by_pty(pty)),
        }
    }

    pub fn leaf_pty(&self, pane: PaneId) -> Option<PtyId> {
        match self {
            PaneNode::Leaf { id, pty } if *id == pane => Some(*pty),
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => {
                first.leaf_pty(pane).or_else(|| second.leaf_pty(pane))
            }
        }
    }

    /// Os ids da árvore: os panes (folhas e splits) em `panes`, os PTYs
    /// das folhas em `ptys`.
    pub fn collect_ids(&self, panes: &mut Vec<PaneId>, ptys: &mut Vec<PtyId>) {
        match self {
            PaneNode::Leaf { id, pty } => {
                panes.push(*id);
                ptys.push(*pty);
            }
            PaneNode::Split {
                id, first, second, ..
            } => {
                panes.push(*id);
                first.collect_ids(panes, ptys);
                second.collect_ids(panes, ptys);
            }
        }
    }

    pub fn leaf_ptys(&self, out: &mut Vec<PtyId>) {
        match self {
            PaneNode::Leaf { pty, .. } => out.push(*pty),
            PaneNode::Split { first, second, .. } => {
                first.leaf_ptys(out);
                second.leaf_ptys(out);
            }
        }
    }

    /// Divide a folha `target`: ela vai para `first`, o PTY novo para
    /// `second`, meio a meio. Devolve o id da folha nova.
    pub fn split_leaf(&mut self, target: PaneId, kind: SplitKind, pty: PtyId) -> Option<PaneId> {
        match self {
            PaneNode::Leaf { id, .. } if *id == target => {
                let new_leaf = PaneNode::leaf(pty);
                let new_id = new_leaf.id();
                let old = std::mem::replace(self, PaneNode::leaf(pty));
                *self = PaneNode::Split {
                    id: Uuid::new_v4(),
                    split: kind,
                    ratio: 0.5,
                    first: Box::new(old),
                    second: Box::new(new_leaf),
                };
                Some(new_id)
            }
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => first
                .split_leaf(target, kind, pty)
                .or_else(|| second.split_leaf(target, kind, pty)),
        }
    }

    /// Tira a folha `target`; o split dela vira o irmão. `None` quando a
    /// árvore inteira some.
    pub fn remove_leaf(self, target: PaneId) -> Option<PaneNode> {
        self.retain(&|id, _| id != target)
    }

    /// Só as folhas de PTY em `valid` ficam (a limpeza do boot).
    pub fn retain_ptys(self, valid: &HashSet<PtyId>) -> Option<PaneNode> {
        self.retain(&|_, pty| valid.contains(&pty))
    }

    fn retain(self, keep: &dyn Fn(PaneId, PtyId) -> bool) -> Option<PaneNode> {
        match self {
            PaneNode::Leaf { id, pty } if !keep(id, pty) => None,
            leaf @ PaneNode::Leaf { .. } => Some(leaf),
            PaneNode::Split {
                id,
                split,
                ratio,
                first,
                second,
            } => match (first.retain(keep), second.retain(keep)) {
                (Some(a), Some(b)) => Some(PaneNode::Split {
                    id,
                    split,
                    ratio,
                    first: Box::new(a),
                    second: Box::new(b),
                }),
                (Some(only), None) | (None, Some(only)) => Some(only),
                (None, None) => None,
            },
        }
    }

    /// Quantos painéis a sequência de splits do mesmo `kind` reparte: um
    /// split de outro tipo conta como um painel só.
    fn span(&self, kind: SplitKind) -> usize {
        match self {
            PaneNode::Split {
                split,
                first,
                second,
                ..
            } if *split == kind => first.span(kind) + second.span(kind),
            _ => 1,
        }
    }

    /// O tipo do split que segura `target` direto e um painel do irmão dele:
    /// por onde reequilibrar depois de fechar `target`.
    pub fn close_hint(&self, target: PaneId) -> Option<(SplitKind, PaneId)> {
        match self {
            PaneNode::Leaf { .. } => None,
            PaneNode::Split {
                split,
                first,
                second,
                ..
            } => {
                if first.id() == target {
                    Some((*split, second.first_leaf()))
                } else if second.id() == target {
                    Some((*split, first.first_leaf()))
                } else {
                    first
                        .close_hint(target)
                        .or_else(|| second.close_hint(target))
                }
            }
        }
    }

    /// Divide por igual os splits do mesmo `kind` no caminho até `target`:
    /// dividir três vezes na mesma direção dá três terços, não 1/2, 1/4, 1/4.
    /// Os outros ramos ficam como o usuário deixou.
    pub fn equalize_toward(&mut self, target: PaneId, kind: SplitKind) -> bool {
        match self {
            PaneNode::Leaf { id, .. } => *id == target,
            PaneNode::Split {
                split,
                ratio,
                first,
                second,
                ..
            } => {
                let found =
                    first.equalize_toward(target, kind) || second.equalize_toward(target, kind);
                if found && *split == kind {
                    let a = first.span(kind) as f64;
                    let b = second.span(kind) as f64;
                    *ratio = (a / (a + b)).clamp(MIN_RATIO, MAX_RATIO);
                }
                found
            }
        }
    }

    /// O ratio do split `target`. `false` quando `target` não é split.
    pub fn set_ratio(&mut self, target: PaneId, value: f64) -> bool {
        match self {
            PaneNode::Leaf { .. } => false,
            PaneNode::Split {
                id,
                ratio,
                first,
                second,
                ..
            } => {
                if *id == target {
                    *ratio = clamp_ratio(value);
                    true
                } else {
                    first.set_ratio(target, value) || second.set_ratio(target, value)
                }
            }
        }
    }

    /// Dá ao pane `target` a fração `share` do split que o contém
    /// diretamente (o `tyba resize`). `false` quando ele não tem vizinho.
    pub fn set_share(&mut self, target: PaneId, share: f64) -> bool {
        match self {
            PaneNode::Leaf { .. } => false,
            PaneNode::Split {
                ratio,
                first,
                second,
                ..
            } => {
                if first.id() == target {
                    *ratio = clamp_ratio(share);
                    true
                } else if second.id() == target {
                    *ratio = clamp_ratio(1.0 - share);
                    true
                } else {
                    first.set_share(target, share) || second.set_share(target, share)
                }
            }
        }
    }

    /// Põe `new` na folha de `old`, no mesmo lugar e com o mesmo id.
    pub fn swap_leaf_pty(&mut self, old: PtyId, new: PtyId) -> Option<PaneId> {
        match self {
            PaneNode::Leaf { id, pty } if *pty == old => {
                *pty = new;
                Some(*id)
            }
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => first
                .swap_leaf_pty(old, new)
                .or_else(|| second.swap_leaf_pty(old, new)),
        }
    }

    /// Troca os PTYs das folhas pelo `remap` (o PTY reaberto no boot assume
    /// o pane do antigo). Folha fora do mapa fica.
    pub fn remap_ptys(&mut self, remap: &HashMap<PtyId, PtyId>) {
        match self {
            PaneNode::Leaf { pty, .. } => {
                if let Some(new) = remap.get(pty) {
                    *pty = *new;
                }
            }
            PaneNode::Split { first, second, .. } => {
                first.remap_ptys(remap);
                second.remap_ptys(remap);
            }
        }
    }

    pub(crate) fn leaf_node(&self, pane: PaneId) -> Option<&PaneNode> {
        match self {
            PaneNode::Leaf { id, .. } if *id == pane => Some(self),
            PaneNode::Leaf { .. } => None,
            PaneNode::Split { first, second, .. } => {
                first.leaf_node(pane).or_else(|| second.leaf_node(pane))
            }
        }
    }

    /// Põe `node` no lugar da folha `pane`. Devolve `node` se não achou.
    pub(crate) fn replace_leaf(&mut self, pane: PaneId, node: PaneNode) -> Result<(), PaneNode> {
        match self {
            PaneNode::Leaf { id, .. } if *id == pane => {
                *self = node;
                Ok(())
            }
            PaneNode::Leaf { .. } => Err(node),
            PaneNode::Split { first, second, .. } => match first.replace_leaf(pane, node) {
                Ok(()) => Ok(()),
                Err(node) => second.replace_leaf(pane, node),
            },
        }
    }

    /// Ratio fora da faixa (arquivo editado à mão, versão antiga) volta para
    /// dentro dela.
    pub(crate) fn clamp_ratios(&mut self) {
        if let PaneNode::Split {
            ratio,
            first,
            second,
            ..
        } = self
        {
            *ratio = clamp_ratio(*ratio);
            first.clamp_ratios();
            second.clamp_ratios();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ratios(node: &PaneNode, out: &mut Vec<f64>) {
        if let PaneNode::Split {
            ratio,
            first,
            second,
            ..
        } = node
        {
            out.push(*ratio);
            ratios(first, out);
            ratios(second, out);
        }
    }

    #[test]
    fn three_splits_in_a_row_give_equal_thirds_and_closing_gives_halves() {
        let a = Uuid::new_v4();
        let mut root = PaneNode::leaf(a);
        let first = root.first_leaf();
        let b = root
            .split_leaf(first, SplitKind::V, Uuid::new_v4())
            .unwrap();
        root.equalize_toward(b, SplitKind::V);
        let c = root.split_leaf(b, SplitKind::V, Uuid::new_v4()).unwrap();
        root.equalize_toward(c, SplitKind::V);
        let mut r = Vec::new();
        ratios(&root, &mut r);
        assert!((r[0] - 1.0 / 3.0).abs() < 1e-9, "{r:?}");
        assert!((r[1] - 0.5).abs() < 1e-9, "{r:?}");

        let (kind, neighbor) = root.close_hint(b).unwrap();
        let mut root = root.remove_leaf(b).unwrap();
        root.equalize_toward(neighbor, kind);
        let mut r = Vec::new();
        ratios(&root, &mut r);
        assert_eq!(r, vec![0.5]);
        assert!(root.contains(first) && root.contains(c) && !root.contains(b));
    }

    #[test]
    fn ratio_and_share_are_clamped_and_leaf_has_neither() {
        let mut root = PaneNode::leaf(Uuid::new_v4());
        let first = root.first_leaf();
        assert!(!root.set_ratio(first, 0.3));
        assert!(!root.set_share(first, 0.3));
        let second = root
            .split_leaf(first, SplitKind::H, Uuid::new_v4())
            .unwrap();
        let split = root.id();
        assert!(root.set_ratio(split, 5.0));
        let mut r = Vec::new();
        ratios(&root, &mut r);
        assert_eq!(r, vec![MAX_RATIO]);
        assert!(root.set_share(second, 0.3));
        let mut r = Vec::new();
        ratios(&root, &mut r);
        assert!((r[0] - 0.7).abs() < 1e-9);
    }

    #[test]
    fn retain_and_remap_keep_the_pane_ids() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut root = PaneNode::leaf(a);
        let pa = root.first_leaf();
        let pb = root.split_leaf(pa, SplitKind::H, b).unwrap();
        root.remap_ptys(&HashMap::from([(b, c)]));
        assert_eq!(root.leaf_pty(pb), Some(c));
        let root = root.retain_ptys(&HashSet::from([c])).unwrap();
        assert_eq!(root, PaneNode::Leaf { id: pb, pty: c });
        assert!(root.retain_ptys(&HashSet::new()).is_none());
    }

    fn three_in_a_row() -> (PaneNode, [PaneId; 3]) {
        let mut root = PaneNode::leaf(Uuid::new_v4());
        let a = root.first_leaf();
        let b = root.split_leaf(a, SplitKind::V, Uuid::new_v4()).unwrap();
        root.equalize_toward(b, SplitKind::V);
        let c = root.split_leaf(b, SplitKind::V, Uuid::new_v4()).unwrap();
        root.equalize_toward(c, SplitKind::V);
        (root, [a, b, c])
    }

    #[test]
    fn equalize_keeps_a_cross_split_as_one_pane() {
        let mut root = PaneNode::leaf(Uuid::new_v4());
        let a = root.first_leaf();
        let b = root.split_leaf(a, SplitKind::V, Uuid::new_v4()).unwrap();
        root.equalize_toward(b, SplitKind::V);
        // Divide o da direita na horizontal: a raiz V continua meio a meio.
        let c = root.split_leaf(b, SplitKind::H, Uuid::new_v4()).unwrap();
        root.equalize_toward(c, SplitKind::H);
        let mut r = Vec::new();
        ratios(&root, &mut r);
        assert_eq!(r, vec![0.5, 0.5]);
    }

    #[test]
    fn closing_the_first_or_the_middle_of_three_gives_halves() {
        for pick in [0, 1] {
            let (root, panes) = three_in_a_row();
            let target = panes[pick];
            let (kind, neighbor) = root.close_hint(target).unwrap();
            let mut root = root.remove_leaf(target).unwrap();
            root.equalize_toward(neighbor, kind);
            let mut r = Vec::new();
            ratios(&root, &mut r);
            assert_eq!(r, vec![0.5], "fechando {pick}");
        }
    }
}
