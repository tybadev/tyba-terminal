//! Inbox de aprovações: toda ação de agente que exige decisão humana
//! passa por aqui. Estado vive no core (princípio #1); o webview só
//! reflete via eventos `approvals://requested` e `approvals://resolved`.
//!
//! Classificação de risco por padrões (docs/SECURITY.md):
//! - verde: read-only. NÃO é "auto-aprovável se o usuário configurar" — é
//!   auto-permitido sempre: `agent/session.rs` mapeia `Green` para
//!   `HookAction::Allow { reason: None }`, sem prompt e sem entrar no inbox.
//!   Ver [`green_allowed`], que é o que garante que a linha seja um comando só.
//! - amarelo: escrita dentro do worktree — o default
//! - vermelho: dano público/irreversível — aprovação humana SEMPRE,
//!   hard-coded, nunca entra em allowlist
//!
//! Push para main/master é RECUSADO pelo core antes de virar pedido.
//! Análise estática de string tem limites e ninguém os cobre hoje. Os dois
//! conhecidos, escritos para não serem redescobertos como surpresa:
//!
//! - `git push` sem refspec com main em checkout passa, porque a branch
//!   corrente não chega até aqui.
//! - O nome do binário pode estar em VALOR de flag do runner, separado do
//!   subcomando: `docker run --entrypoint git img push origin main` não é
//!   recusado. Fechar isso pede decodificar a CLI de cada runner — a lista que
//!   [`git_positions`] existe para não ter.
//! - O push pode não estar escrito na linha que o executa. Variável
//!   (`P=push; git $P origin main`), apelido (`alias gp='git push origin main'`
//!   e `git config alias.p 'push origin main'`, que publicam quando `gp`/`git p`
//!   rodarem depois) e codificação (`echo <base64> | base64 -d | sh`) escondem
//!   o texto de uma análise que só lê o que está escrito. O QUARTO conserto
//!   fechou a composição — a saída de um comando virando comando — e este eixo
//!   é o vizinho dela que continua aberto: aqui não há texto para achar.
//!
//! Enquanto isso, a promessa deste módulo é sobre o que está ESCRITO no
//! comando — dizer mais do que isso seria dar por coberto um buraco que
//! continua aberto.

pub mod hybrid;
pub mod tool_action;
pub mod tool_risk;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

use crate::session::SessionId;

pub type SharedApprovals = Arc<ApprovalsManager>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RiskLevel {
    Green,
    Yellow,
    Red,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Approved,
    Denied,
    ApprovedAlways,
}

impl Decision {
    pub fn is_approval(self) -> bool {
        matches!(self, Decision::Approved | Decision::ApprovedAlways)
    }
}

/// Por que uma ação é vermelha. Existe para o dono saber **por que** está
/// sendo perguntado (R4 do fluxo híbrido) — sem ele, "caminho fora do
/// worktree" parece arbitrário.
///
/// Chega ao webview como `{ key, arg? }` ([`RedReason::key`] e
/// [`RedReason::arg`]): a chave é estável e é a interface que traduz; o core
/// não escreve texto de UI aqui.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedReason {
    /// `sudo`.
    Sudo,
    /// Rede iniciada por comando do shell (`curl`, `wget`).
    Network,
    /// Saída canalizada para um shell (`| sh`, `| bash`).
    PipeToShell,
    /// `rm` com `-r` e `-f`.
    RecursiveForceRemove,
    /// Mudança de permissões (`chmod`, `chown`).
    Permissions,
    /// `git push` — e todo push para main/master, que o core recusa.
    GitPush,
    /// `gh pr create`.
    PrCreate,
    /// Escrita na forja (GitHub/GitLab) em nome do dono, por `gh`/`glab`:
    /// merge, review, comentário, issue, release, workflow, `api` com método
    /// que escreve. `action` é o resumo do que casou (`gh pr merge`,
    /// `glab api POST`) — vai ao webview como `arg`.
    ForgeWrite { action: String },
    /// Escrita (ou caminho citado no shell) fora do worktree da sessão.
    OutsideWorktree { path: String },
    /// Ferramenta de rede do agente (`WebFetch`, `WebSearch`, `web_search`).
    WebAccess,
    /// Escrita na configuração de permissões do Claude
    /// (`.claude/settings.json`, `.claude/settings.local.json`).
    ClaudeConfigWrite,
}

impl RedReason {
    /// Chave estável (i18n) do motivo. Mudar uma chave quebra a tradução.
    pub fn key(&self) -> &'static str {
        match self {
            RedReason::Sudo => "sudo",
            RedReason::Network => "network",
            RedReason::PipeToShell => "pipe_to_shell",
            RedReason::RecursiveForceRemove => "recursive_force_remove",
            RedReason::Permissions => "permissions",
            RedReason::GitPush => "git_push",
            RedReason::PrCreate => "pr_create",
            RedReason::ForgeWrite { .. } => "forge_write",
            RedReason::OutsideWorktree { .. } => "outside_worktree",
            RedReason::WebAccess => "web_access",
            RedReason::ClaudeConfigWrite => "claude_config_write",
        }
    }

    /// Argumento da tradução, quando o motivo tem um (o caminho, no
    /// [`RedReason::OutsideWorktree`]; a ação, no [`RedReason::ForgeWrite`]).
    pub fn arg(&self) -> Option<&str> {
        match self {
            RedReason::OutsideWorktree { path } => Some(path),
            RedReason::ForgeWrite { action } => Some(action),
            _ => None,
        }
    }
}

impl Serialize for RedReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            key: &'static str,
            #[serde(skip_serializing_if = "Option::is_none")]
            arg: Option<&'a str>,
        }
        Wire {
            key: self.key(),
            arg: self.arg(),
        }
        .serialize(serializer)
    }
}

/// Resultado da classificação: o nível e, só quando vermelho, o porquê.
pub type Classification = (RiskLevel, Option<RedReason>);

pub(crate) fn red(reason: RedReason) -> Classification {
    (RiskLevel::Red, Some(reason))
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    pub id: u64,
    pub session_id: SessionId,
    /// Texto exibido: inteiro até [`tool_action::DISPLAY_MAX_BYTES`], com
    /// marcador de corte visível acima disso.
    pub command: String,
    pub cwd: Option<String>,
    pub risk: RiskLevel,
    /// Por que é vermelho (`None` fora do vermelho).
    pub risk_reason: Option<RedReason>,
    /// Chave do "sempre permitir" da sessão — o texto de sempre (cortado em
    /// 500 caracteres). Fica no core: o webview não precisa dela.
    #[serde(skip)]
    pub allowlist_key: String,
    /// O que o agente disse que está tentando fazer (stream-json), quando houver.
    pub context: Option<String>,
    pub requested_at_ms: u64,
    /// Subagente que pediu (o `agent_id` do hook, sem o prefixo `agent-`).
    /// `None` é o agente principal. Só serve para o painel Agentes pôr o
    /// selo âmbar na linha certa; não muda a decisão.
    pub agent_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApprovalResolved {
    pub id: u64,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolution {
    pub decision: Decision,
    pub feedback: Option<String>,
}

impl Resolution {
    pub fn denied() -> Self {
        Self {
            decision: Decision::Denied,
            feedback: None,
        }
    }
}

fn word_tokens(command: &str) -> Vec<&str> {
    command.split_whitespace().collect()
}

/// Separadores de shell: depois de qualquer um deles pode começar um comando
/// novo.
///
/// Casados como CARACTERE, não como token. `echo x;git push origin main` não
/// tem espaço em volta do `;`, então `;git` chega inteiro ao `split_whitespace`
/// — casar o separador por token deixaria a forma colada passar batido.
const COMMAND_SEPARATORS: &[char] = &[';', '&', '|', '\n', '\r', '(', ')', '{', '}', '`'];

/// Comandos cujos argumentos são TEXTO, nunca comando.
///
/// É a única exceção à varredura de [`git_positions`], e é a única direção
/// deste módulo que falha ABERTO: o que entra aqui deixa de ser varrido. Por
/// isso a lista é curta e só tem emissor e buscador de texto — programa que não
/// tem, em nenhuma flag documentada, forma de executar um argumento. `sed` e
/// `awk` ficam de fora de propósito: `sed 's/x/y/e'` e `awk 'BEGIN{system(…)}'`
/// executam.
///
/// A lista existe para um caso conhecido e só para ele: `echo git push main` e
/// `grep -r 'git push origin main' docs` não podem virar recusa, porque um
/// `echo` recusado não tem contorno. Deixar um programa de texto DE FORA custa
/// um falso positivo; colocar um que executa custa o push publicado — por isso
/// crescer esta lista é a mudança perigosa deste arquivo, não encurtá-la.
///
/// `rg` e `ag` estavam aqui e SAÍRAM: os dois executam por flag documentada.
/// `rg --pre COMMAND` roda um pré-processador por arquivo e
/// `rg --hostname-bin COMMAND` roda um comando; `ag --pager COMMAND` entrega a
/// string a `popen()`, que é `sh -c` — `ag --pager "git push origin main" x .`
/// era o push escrito na linha saindo sem recusa nenhuma.
///
/// Distinguir `rg` COM flag executora de `rg` sem ela foi considerado e
/// recusado por duas razões. A primeira é a que já abriu este arquivo duas
/// vezes: lista de nomes falha ABERTO no nome que ela ainda não tem, e
/// `--hostname-bin` é de 2023 — o próximo chega sem avisar. A segunda é
/// definitiva: `RIPGREP_CONFIG_PATH=./cfg rg pattern` traz `--pre` de um
/// arquivo, e a flag não aparece em lugar nenhum da linha. A promessa deste
/// módulo é sobre o que está ESCRITO no comando, e a distinção não pode ser
/// feita a partir do que está escrito.
///
/// O limite honesto da lista: ela fala de NOME, e nome não fixa binário. Quem
/// põe um `grep` que executa (o `--filter=COMMANDS` do `ugrep`, por exemplo) na
/// frente do PATH derruba a garantia — igual a qualquer outra análise estática
/// de string, e por isso não é o que esta lista promete.
const TEXT_ONLY_COMMANDS: &[&str] = &["echo", "printf", "grep", "egrep", "fgrep"];

/// Caracteres que tiram a saída de um comando da tela.
///
/// Este é o alfabeto da composição de shell, e a razão de ele existir é o
/// QUARTO conserto deste arquivo. Um passe é concedido a um SEGMENTO, mas o
/// valor de um segmento depende de para onde vai o stdout dele: `echo git push
/// origin main` é texto, e `echo git push origin main | zsh` é o push. O corte
/// de [`COMMAND_SEPARATORS`] separa em `|`, então quem EMITE o texto e quem o
/// EXECUTA viravam segmentos analisados independentemente — o primeiro ganhava
/// o passe, o segundo não tinha `git` nenhum, e a linha saía AMARELA, que é o
/// nível que entra na allowlist de "sempre permitir" da sessão.
///
/// A regra adotada é a grosseira de propósito: nenhum passe vale numa linha que
/// tenha qualquer um destes caracteres, esteja ele onde estiver. A alternativa
/// considerada e recusada foi a fina — negar o passe só ao estágio cujo stdout
/// está canalizado —, e ela é insuficiente por um caso concreto:
/// `sh -c "$(cat x | grep 'git push origin main')"` canaliza para o `grep`, que
/// é o ÚLTIMO estágio e portanto teria stdout "livre"; quem captura é o `$()`
/// em volta, que o corte em segmentos já desmontou. Rastrear isso pede
/// reconstruir o aninhamento que o `split` desfaz — precisão que este módulo
/// não tem como sustentar, no arquivo que já vazou quatro vezes por excesso de
/// precisão.
///
/// **Alfabeto, não vocabulário.** A lista é de CARACTERES, não de construções:
/// cano, redirecionamento, here-string, here-doc, substituição de comando,
/// substituição de processo e o `%…%` do `cmd` se escrevem todos com um destes
/// sete. Construção nova cai na regra sem ninguém precisar saber o nome dela —
/// é o mesmo motivo de [`git_positions`] varrer toda posição em vez de manter
/// lista de runners.
///
/// `;`, `&`, `\n` e `\r` ficam de FORA de propósito: eles sequenciam, não
/// capturam. `echo git push origin main; ls` manda o texto para a tela, e
/// recusar ali seria um `echo` recusado sem contorno — exatamente o custo que
/// [`TEXT_ONLY_COMMANDS`] existe para evitar.
const OUTPUT_ROUTING: &[char] = &['|', '>', '<', '`', '$', '(', ')'];

/// Se as exceções da varredura valem nesta linha.
///
/// Decidido sobre a LINHA INTEIRA e antes do corte em segmentos, porque é o
/// corte que destrói a relação entre quem emite e quem executa. Vale para TODO
/// passe — [`TEXT_ONLY_COMMANDS`] e [`message_operand_mask`] —, e não só para o
/// que apareceu no relato: os dois são "não varra isto", e os dois assumem a
/// mesma coisa, que o texto continue texto. Passe novo neste arquivo nasce
/// gasto por aqui, ou repete o buraco.
///
/// A direção é monotônica: este portão só DESLIGA exceção, nunca liga. Nenhuma
/// linha recusada antes deixa de ser recusada por causa dele.
fn passes_allowed(command: &str) -> bool {
    !command.contains(OUTPUT_ROUTING)
}

/// Tokens de UM segmento, com a palavra cortada no caractere que a termina.
///
/// Achado pela varredura do alfabeto do QUARTO conserto, e é um buraco que já
/// existia antes dele: `git push origin main>/dev/null` NÃO era recusado. O
/// motivo é que `>` não separa comando — [`COMMAND_SEPARATORS`] não o tem, e
/// com razão, porque separar ali esconderia o push de
/// `git -C /repo>x push origin main` num segundo segmento. Sem separar e sem
/// cortar, o `split_whitespace` entregava `main>/dev/null` como UM token, e
/// `is_trunk_ref` comparava essa string inteira com `main`. Um push para a
/// trunk escrito por extenso, sem obfuscação nenhuma, saía sem recusa; a forma
/// `git push>x origin main` ainda saía AMARELA.
///
/// O corte é semântico, não só conservador: depois de `>` ou `<` vem o NOME DO
/// ARQUIVO do redirecionamento, que nunca é um programa, e depois de `$` vem
/// uma expansão que não está escrita na linha. Descartar essas caudas não perde
/// nada que este módulo prometa analisar, e mantém colados os tokens que o
/// casamento precisa ver em sequência — é por isso que o corte TRUNCA em vez de
/// partir em dois: partir empurraria a cauda para o meio do casamento
/// (`git>x push` viraria `git`, `x`, `push`, e `x` tomaria o lugar do
/// subcomando).
///
/// Cortar por [`OUTPUT_ROUTING`] cobre exatamente `<`, `>` e `$`: os outros
/// quatro caracteres da lista também estão em [`COMMAND_SEPARATORS`] e já
/// partiram o segmento antes de chegar aqui. Usar a mesma constante nos dois
/// lugares é de propósito — caractere novo em [`OUTPUT_ROUTING`] vira portão e
/// terminador de palavra de uma vez, sem as duas leituras divergirem.
fn segment_tokens(segment: &str) -> Vec<&str> {
    segment
        .split_whitespace()
        .map(|token| token.split(OUTPUT_ROUTING).next().unwrap_or(token))
        .filter(|token| !token.is_empty())
        .collect()
}

/// Flags globais do `git` que consomem o argumento SEGUINTE.
///
/// São elas que furavam o casamento: com `git -C /repo push`, o subcomando
/// deixa de ser o token logo depois do `git`, e a comparação ingênua devolvia
/// "não é push" para um push. A forma grudada (`--git-dir=…`) não precisa de
/// lista: é um token só, e cai na regra geral de flag.
const GIT_GLOBAL_FLAGS_WITH_VALUE: &[&str] = &[
    "-C",
    "-c",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--exec-path",
    "--config-env",
    "--super-prefix",
    "--attr-source",
];

/// Tira aspas e barras invertidas de UM token antes do casamento.
///
/// Sem isso `git push origin "main"` e `git push origin ma\in` chegam ao
/// comparador como refname diferente de `main` e escapam da recusa. O preço é
/// um falso positivo em texto citado que contenha separador (`echo "; git push
/// origin main"`), e esse é o lado certo de errar: recusa a mais custa um
/// "não" ao agente, recusa a menos publica na main.
///
/// **Por token, nunca na linha inteira.** Aplicado na linha, este `replace`
/// comia também a barra que separa diretório no Windows: `C:\Program Files\Git\
/// bin\git.exe push origin main` virava `C:Program FilesGitbingit.exe …`, o
/// nome do programa dava `C:Program`, e o push para main não era recusado nem
/// pintado de vermelho — ficava amarelo, que é o nível que entra na allowlist
/// de "sempre permitir" da sessão.
fn unquote(token: &str) -> String {
    token.replace(['"', '\'', '\\'], "")
}

/// Onde a barra invertida é separador e onde é escape.
///
/// O mesmo caractere é as duas coisas e o mesmo texto não pode ser as duas: no
/// Windows `\` separa diretório (`C:\Git\bin\git.exe`), no shell POSIX escapa o
/// caractere seguinte (`gi\t` é `git`). A divisão adotada é por posição:
///
/// - **Token do programa**: vale a leitura de caminho. Primeiro corta em `/` e
///   `\` e fica com o último pedaço; só então tira aspas e `.exe`. Era essa
///   ordem que o unquote de linha inteira invertia.
/// - **Qualquer outro token**: vale a leitura de escape, feita por [`unquote`].
///   Refname de git não pode conter `\` (`git check-ref-format` recusa), então
///   num refspec a barra só pode ser escape de shell — tirá-la ali não perde
///   informação.
///
/// Como no token do programa as duas leituras se excluem, ele é testado nas
/// duas por [`program_is`] e basta uma casar: fechar o caminho do Windows não
/// pode reabrir o do POSIX.
fn program_name(token: &str) -> &str {
    let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
    let base = base.trim_matches(|c| c == '"' || c == '\'');
    strip_exe(base)
}

/// `.exe` sai sem olhar caixa: `GIT.EXE` roda igual a `git.exe` no Windows.
fn strip_exe(name: &str) -> &str {
    name.len()
        .checked_sub(4)
        .filter(|&cut| name.is_char_boundary(cut) && name[cut..].eq_ignore_ascii_case(".exe"))
        .map_or(name, |cut| &name[..cut])
}

/// Roda `pred` sobre os nomes possíveis do programa nomeado por `token`.
fn program_is(token: &str, pred: impl Fn(&str) -> bool) -> bool {
    if pred(program_name(token)) {
        return true;
    }
    // Leitura de escape do POSIX — só difere da de caminho quando há barra
    // invertida no token, daí o teste antes de alocar.
    token.contains('\\') && pred(program_name(&unquote(token)))
}

fn is_git_program(token: &str) -> bool {
    program_is(token, |name| name.eq_ignore_ascii_case("git"))
}

/// `FOO=bar` na frente do comando é ambiente, não comando.
fn is_assignment(token: &str) -> bool {
    !token.starts_with('-')
        && token.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
        })
}

/// `FOO=bar` continua sendo ambiente mesmo citado — `"FOO=bar" git push` não
/// engana o casamento só por causa das aspas.
fn is_assignment_token(token: &str) -> bool {
    is_assignment(token) || (token.contains(['"', '\'']) && is_assignment(&unquote(token)))
}

/// Primeiro token que não é atribuição de ambiente — onde o comando começa.
fn command_start(tokens: &[&str]) -> usize {
    let mut at = 0;
    while tokens.get(at).is_some_and(|t| is_assignment_token(t)) {
        at += 1;
    }
    at
}

/// TODA posição em que um `git` pode estar rodando neste segmento.
///
/// A largura desta varredura é a decisão de segurança do módulo, e ela vem de
/// duas perguntas que parecem uma só e não são: "quem é o programa desta
/// linha?" e "esta linha publica na main?". A primeira é um problema de
/// parsing de shell que ninguém resolve com análise estática; a segunda só
/// precisa de uma resposta conservadora.
///
/// A versão anterior respondia a segunda pergunta com a primeira: aceitava
/// `git` na primeira posição, atrás de uma lista de wrappers (`sudo`, `bash
/// -c`, `cmd /c`) ou atrás de um caminho, e devolvia "não é comando" para
/// qualquer outro. `ssh host git push origin main`, `docker exec c git push
/// origin main` e `kubectl exec pod -- git push origin main` caíam no "não" —
/// não eram recusados e ainda saíam AMARELOS, que é o nível que entra na
/// allowlist de "sempre permitir" da sessão. E o app tem broadcast por SSH: o
/// primeiro deles é o caminho normal do produto, não um contorno exótico.
///
/// Completar a lista de runners não é opção — `ssh`, `docker`, `podman`,
/// `kubectl`, `nix-shell`, `flatpak`, `toolbox`, `distrobox`, `lxc`, o próximo
/// —, porque uma lista de quem executa comando falha ABERTO no nome que ela
/// ainda não tem, em silêncio, e foi exatamente assim que este arquivo abriu a
/// porta duas vezes. Aqui a regra é a inversa: qualquer token `git` isolado
/// conta, venha atrás de quem vier. Binário novo no mundo cai na regra sem
/// ninguém precisar saber o nome dele.
///
/// Varre TODAS as posições, não a primeira: em `nix-shell -p git --run git
/// push origin main` o primeiro `git` é valor de flag do wrapper, e parar nele
/// faria o subcomando cair em `--run`.
///
/// O preço são falsos positivos medidos: `git grep 'git push origin main'` e
/// `./tool git push origin main` passam a ser recusados (o segundo era
/// permitido de propósito antes — o `git` ali pode mesmo ser argumento de um
/// binário local). É o lado certo de errar, o mesmo já documentado em
/// [`unquote`]: recusa a mais custa um "não" que o usuário reescreve; recusa a
/// menos publica num repositório público, e isso não volta atrás. A única
/// exceção é [`TEXT_ONLY_COMMANDS`], para o caso em que a recusa não teria
/// contorno nenhum (`echo git push main`) — e ela só vale quando
/// [`passes_allowed`] concorda, porque `echo` que emite para a tela é texto e
/// `echo` canalizado é o comando que ele escreve.
fn git_positions<'a>(tokens: &'a [&'a str], passes: bool) -> impl Iterator<Item = usize> + 'a {
    program_positions(tokens, passes, is_git_program)
}

/// [`git_positions`] para qualquer programa: a mesma varredura de toda
/// posição, com a mesma única exceção ([`TEXT_ONLY_COMMANDS`] atrás de
/// [`passes_allowed`]). É por ela que `gh`/`glab` são achados atrás de
/// `command`, `env`, caminho absoluto ou `bash -c "…"`.
fn program_positions<'a>(
    tokens: &'a [&'a str],
    passes: bool,
    is_program: fn(&str) -> bool,
) -> impl Iterator<Item = usize> + 'a {
    let scan = !passes
        || !tokens.get(command_start(tokens)).is_some_and(|token| {
            program_is(token, |name| {
                TEXT_ONLY_COMMANDS
                    .iter()
                    .any(|c| c.eq_ignore_ascii_case(name))
            })
        });
    tokens
        .iter()
        .enumerate()
        .filter_map(move |(at, token)| (scan && is_program(token)).then_some(at))
}

/// Uma invocação de `git` encontrada num segmento.
struct GitCall<'a> {
    /// Já sem aspas: `git "push"` é push.
    subcommand: String,
    args: &'a [&'a str],
    /// Índice de `args[0]` no segmento inteiro. Sem ele, [`message_operand_mask`]
    /// teria a fatia mas não saberia onde ela começa.
    args_at: usize,
}

/// Último token do valor da flag em `at`.
///
/// Valor citado e com espaço (`-C "C:\meu repo"`) chega partido pelo
/// `split_whitespace`. Consumir só o primeiro token faria o subcomando cair no
/// miolo do caminho — `git -C "C:\meu repo" push origin main` deixava de ser
/// push. Aspas que nunca fecham devolvem o próprio `at`: engolir o resto da
/// linha esconderia o push em vez de achá-lo.
fn quoted_value_end(tokens: &[&str], at: usize) -> usize {
    quoted_value_span_end(tokens, at).unwrap_or(at)
}

/// Igual a [`quoted_value_end`], mas separa os dois casos que ele funde.
///
/// `quoted_value_end` devolve o próprio `at` tanto para "valor de um token só"
/// quanto para "aspa que nunca fecha", e para achar o subcomando tanto faz. Para
/// [`message_operand_mask`] não tanto faz: lá o retorno vira um SALTO na
/// varredura, e saltar por causa de uma aspa que não fecha seria esconder o que
/// vem depois. `None` é o caso da aspa aberta, e quem salta trata como
/// "não salta".
fn quoted_value_span_end(tokens: &[&str], at: usize) -> Option<usize> {
    let Some(value) = tokens.get(at) else {
        return Some(at);
    };
    let Some(quote) = value.chars().next().filter(|c| *c == '"' || *c == '\'') else {
        return Some(at);
    };
    if value.len() > 1 && value.ends_with(quote) {
        return Some(at);
    }
    tokens[at + 1..]
        .iter()
        .position(|t| t.ends_with(quote))
        .map(|pos| at + 1 + pos)
}

/// A invocação de `git` que começa na posição `git_at`.
fn git_call_at<'a>(tokens: &'a [&'a str], git_at: usize) -> Option<GitCall<'a>> {
    let mut at = git_at + 1;
    while let Some(&token) = tokens.get(at) {
        let flag = unquote(token);
        if !flag.starts_with('-') {
            break;
        }
        at += 1;
        if GIT_GLOBAL_FLAGS_WITH_VALUE.contains(&flag.as_str()) {
            at = quoted_value_end(tokens, at) + 1;
        }
    }
    let subcommand = unquote(tokens.get(at)?);
    Some(GitCall {
        subcommand,
        args: &tokens[at + 1..],
        args_at: at + 1,
    })
}

/// Subcomandos de `git` cujo `-m` carrega TEXTO escrito por humano.
///
/// Fail-closed por omissão: subcomando que falte aqui continua com a varredura
/// inteira em cima dos argumentos — perde-se um falso positivo, nunca a recusa.
/// `revert` e `cherry-pick` ficam de fora de propósito, e não por esquecimento:
/// o `-m` deles é número de mainline, não mensagem. `branch -m` também não
/// entra — ali `-m` é rename, e o operando é nome de branch.
const GIT_MESSAGE_SUBCOMMANDS: &[&str] = &["commit", "tag", "merge", "stash", "notes"];

/// `-m`, `--message`, e o cluster curto terminado em `m` (`git commit -am`).
///
/// A forma GRUDADA não precisa entrar: `--message=git push origin main` e
/// `-m'git push origin main'` deixam o `git` colado na flag num token só, e
/// `program_name` desse token nunca resolve para `git` — o casamento já não
/// acontece. Aspa em volta da própria flag (`git commit '-m' …`) não é
/// reconhecida aqui e cai de volta na recusa: é o lado seguro de errar.
fn is_message_flag(token: &str) -> bool {
    token == "--message"
        || (token.len() > 1
            && token.starts_with('-')
            && !token.starts_with("--")
            && token.ends_with('m'))
}

/// Posições do segmento que são operando de `-m` de um `git` que carrega
/// mensagem — conteúdo, não posição de programa.
///
/// Existe por um custo assimétrico. `git commit -m "git push origin main"`
/// tokeniza para `[git, commit, -m, "git, push, origin, main"]`, casa na
/// posição 3 e caía na recusa hard-coded do core: um "não" incondicional e
/// não-allowlistável. Um `grep` recusado se reescreve trocando o programa; uma
/// mensagem de commit é conteúdo, e num repositório que DOCUMENTA a regra
/// (este) a frase costuma ser o assunto do commit.
///
/// **O que esta exceção NÃO é.** Não é "argumento de git não é programa" —
/// isso seria falso e perigoso: `git submodule foreach`, `git bisect run`,
/// `git rebase -x` e `git filter-branch --tree-filter` executam o que recebem,
/// e a varredura precisa continuar por cima deles. O salto vale para o operando
/// de `-m` de um dos [`GIT_MESSAGE_SUBCOMMANDS`], e para mais nada.
///
/// **Por que não reabre o caminho principal.** O salto é duplamente
/// condicionado: só depois de um `git <subcomando de mensagem>` identificado no
/// MESMO segmento, e só sobre o operando daquela flag. Num segmento assim quem
/// roda é o `git` — os tokens restantes são argumentos dele, não de um runner,
/// então `ssh host -m … git push` e `docker run -m 512m img git push` não
/// ganham salto nenhum. E substituição de comando dentro da mensagem
/// (`-m "$(git push origin main)"`) já sai como segmento próprio no corte por
/// caractere de [`COMMAND_SEPARATORS`], onde é varrida inteira.
///
/// O falso positivo continua nas flags irmãs que também carregam texto
/// (`--author`, `--date`): elas não entram porque cada nome aqui alarga o
/// buraco, e nenhuma delas tem o custo do `-m`.
fn message_operand_mask(tokens: &[&str], passes: bool) -> Vec<bool> {
    // Sem passe na linha não há máscara: ver [`passes_allowed`]. O salto da
    // mensagem é um passe como o de [`TEXT_ONLY_COMMANDS`] e cai pelo mesmo
    // portão, mesmo não tendo sido ele o do relato — o custo é o commit cuja
    // mensagem CITA um push de trunk numa linha com cano ou redirecionamento
    // virar recusa, e o benefício é não haver passe fora do portão.
    if !passes {
        return Vec::new();
    }
    // Sem `-m` no segmento não há o que marcar, e é o caso da esmagadora
    // maioria: sai antes de varrer de novo.
    if !tokens.iter().any(|token| is_message_flag(token)) {
        return Vec::new();
    }
    let mut mask = vec![false; tokens.len()];
    for git_at in git_positions(tokens, passes) {
        let Some(call) = git_call_at(tokens, git_at) else {
            continue;
        };
        if !GIT_MESSAGE_SUBCOMMANDS.contains(&call.subcommand.as_str()) {
            continue;
        }
        for (offset, token) in call.args.iter().enumerate() {
            if !is_message_flag(token) {
                continue;
            }
            let operand = call.args_at + offset + 1;
            // Aspa que não fecha não vira salto — ver [`quoted_value_span_end`].
            let Some(end) = quoted_value_span_end(tokens, operand) else {
                continue;
            };
            for slot in mask.iter_mut().take(end + 1).skip(operand) {
                *slot = true;
            }
        }
    }
    mask
}

/// Roda o predicado sobre cada invocação de `git` da linha.
///
/// O corte em separadores é por CARACTERE e ignora aspas de propósito: `echo
/// "; git push origin main"` vira dois segmentos e é recusado. Falso positivo
/// conhecido e aceito — ver [`unquote`].
///
/// Basta UMA invocação casar. Um segmento pode ter várias (`git grep … && git
/// push …` já vem partido pelo separador, mas `nix-shell -p git --run git
/// push` não), e exigir que fosse a primeira era como o push se escondia.
///
/// A única posição pulada é a de operando de mensagem — ver
/// [`message_operand_mask`], que documenta por que o salto não reabre o
/// caminho principal.
///
/// **Onde o passe é decidido.** Fora do laço, sobre a linha inteira. Toda
/// exceção deste módulo é concedida a um SEGMENTO, e nenhum segmento sabe para
/// onde vai o próprio stdout depois do corte — por isso [`passes_allowed`] roda
/// aqui e desce como parâmetro, em vez de cada exceção decidir sozinha.
fn any_git_call(command: &str, predicate: impl Fn(&GitCall) -> bool) -> bool {
    // Decidido na linha inteira e uma vez só, antes do corte: é o corte que
    // separa quem emite o texto de quem o executa. Ver [`passes_allowed`].
    let passes = passes_allowed(command);
    for segment in command.split(|c| COMMAND_SEPARATORS.contains(&c)) {
        let tokens = segment_tokens(segment);
        let message = message_operand_mask(&tokens, passes);
        for at in git_positions(&tokens, passes) {
            if message.get(at).copied().unwrap_or(false) {
                continue;
            }
            if git_call_at(&tokens, at).is_some_and(|call| predicate(&call)) {
                return true;
            }
        }
    }
    false
}

/// CLIs de forja: escrevem no GitHub/GitLab com a credencial do dono.
fn is_forge_program(token: &str) -> bool {
    program_is(token, |name| {
        name.eq_ignore_ascii_case("gh") || name.eq_ignore_ascii_case("glab")
    })
}

/// Flags de `gh`/`glab` que consomem o argumento SEGUINTE e podem vir antes
/// do subcomando (`gh -R dono/repo pr merge 1`). Flag desconhecida com valor
/// separado faz o valor virar "grupo" — e grupo desconhecido é vermelho (ver
/// [`forge_write`]), então o erro cai do lado seguro.
const FORGE_FLAGS_WITH_VALUE: &[&str] = &["-R", "--repo", "--hostname", "-g", "--group"];

/// Próximo token que não é flag, a partir de `at`, pulando o valor das flags
/// de [`FORGE_FLAGS_WITH_VALUE`]. Devolve o índice.
fn skip_forge_flags(tokens: &[&str], mut at: usize) -> Option<usize> {
    while let Some(token) = tokens.get(at) {
        let flag = unquote(token);
        if !flag.starts_with('-') {
            return Some(at);
        }
        at += 1;
        if FORGE_FLAGS_WITH_VALUE.contains(&flag.as_str()) {
            at = quoted_value_end(tokens, at) + 1;
        }
    }
    None
}

/// Ações de `gh`/`glab` que só leem — da forja ou para a máquina local
/// (`checkout`, `clone`, `download`). Valem em qualquer grupo.
///
/// É uma lista do que LÊ, não do que escreve, de propósito: lista de quem
/// escreve falha ABERTO no subcomando que ela ainda não tem (`gh pr
/// update-branch`, `gh gist create`, `gh secret set`, o próximo), e é a mesma
/// lição de [`git_positions`]. O custo é ação inofensiva fora da lista virar
/// vermelha — um clique a mais, nunca um merge sem aprovação.
const FORGE_READ_ACTIONS: &[&str] = &[
    "view", "list", "ls", "get", "status", "checks", "diff", "checkout", "clone", "download",
    "watch", "trace",
];

/// Grupos de `gh`/`glab` que só leem por inteiro, qualquer que seja a ação.
const FORGE_READ_GROUPS: &[&str] = &[
    "help",
    "version",
    "completion",
    "search",
    "status",
    "browse",
];

/// `gh api`/`glab api` escreve? Método explícito diferente de GET escreve;
/// sem método, campo (`-f`, `-F`, `--field`, `--raw-field`) ou `--input`
/// faz o CLI mandar POST por conta própria.
fn api_write_method(args: &[&str]) -> Option<String> {
    let mut method: Option<String> = None;
    let mut has_body = false;
    let mut at = 0;
    while let Some(token) = args.get(at) {
        let arg = unquote(token);
        let (flag, glued) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag.to_string(), Some(value)),
            _ => (arg.clone(), None),
        };
        if flag == "-X" || flag == "--method" {
            let value = glued
                .map(str::to_string)
                .or_else(|| args.get(at + 1).map(|v| unquote(v)));
            method = value.map(|v| v.to_ascii_uppercase());
            at += 1;
        } else if let Some(value) = flag.strip_prefix("-X").filter(|v| !v.is_empty()) {
            method = Some(value.to_ascii_uppercase());
        } else if matches!(flag.as_str(), "--field" | "--raw-field" | "--input")
            || flag.starts_with("-f")
            || flag.starts_with("-F")
        {
            has_body = true;
        }
        at += 1;
    }
    match method {
        Some(m) if m == "GET" => None,
        Some(m) => Some(m),
        None => has_body.then(|| "POST".to_string()),
    }
}

/// A primeira invocação de `gh`/`glab` da linha que escreve na forja, já
/// resumida para o motivo (`gh pr merge`, `glab api POST`).
///
/// A varredura é a de [`any_git_call`]: toda posição, todo segmento, com o
/// passe de texto e o salto de mensagem de commit valendo do mesmo jeito.
fn forge_write(command: &str) -> Option<String> {
    let passes = passes_allowed(command);
    for segment in command.split(|c| COMMAND_SEPARATORS.contains(&c)) {
        let tokens = segment_tokens(segment);
        let message = message_operand_mask(&tokens, passes);
        for at in program_positions(&tokens, passes, is_forge_program) {
            if message.get(at).copied().unwrap_or(false) {
                continue;
            }
            let program = program_name(tokens[at]).to_ascii_lowercase();
            // `gh` sozinho, ou só com flags (`gh --help`), não faz nada.
            let Some(group_at) = skip_forge_flags(&tokens, at + 1) else {
                continue;
            };
            let group = unquote(tokens[group_at]);
            if FORGE_READ_GROUPS.contains(&group.as_str()) {
                continue;
            }
            if group == "api" {
                // Todos os argumentos: `-X` pode vir antes do endpoint.
                if let Some(method) = api_write_method(&tokens[group_at + 1..]) {
                    return Some(format!("{program} api {method}"));
                }
                continue;
            }
            let action = skip_forge_flags(&tokens, group_at + 1).map(|a| unquote(tokens[a]));
            match action {
                Some(action) if FORGE_READ_ACTIONS.contains(&action.as_str()) => {}
                Some(action) => return Some(format!("{program} {group} {action}")),
                // Grupo sem ação (`gh pr`) só imprime ajuda.
                None => {}
            }
        }
    }
    None
}

/// O destino de um refspec é o que vem depois do último `:` — `HEAD:main`,
/// `HEAD:refs/heads/main`, `:main` (delete) e `+main` (force) chegam todos em
/// `main`.
fn is_trunk_ref(raw: &str) -> bool {
    let spec = raw.trim_start_matches('+');
    let dest = spec.rsplit(':').next().unwrap_or(spec);
    let dest = dest.strip_prefix("refs/heads/").unwrap_or(dest);
    dest == "main" || dest == "master"
}

fn pushes_to_trunk(args: &[&str]) -> bool {
    args.iter().any(|raw| {
        // Argumento é o território da leitura de escape da barra invertida —
        // ver [`program_name`].
        let arg = unquote(raw);
        // `--all` e `--mirror` não nomeiam ref nenhuma e levam TODAS as branches
        // locais junto: é push para main sem escrever "main".
        if arg == "--all" || arg == "--mirror" {
            return true;
        }
        !arg.starts_with('-') && is_trunk_ref(&arg)
    })
}

/// Regra hard-coded do core: push para main/master nunca vira pedido de
/// aprovação — é recusado na hora. Cobre nome direto, refspec (`HEAD:main`),
/// force-push (`+main`) e as flags globais do git no meio (`git -C /repo push`).
pub fn is_refused_by_core(command: &str) -> bool {
    any_git_call(command, |call| {
        call.subcommand == "push" && pushes_to_trunk(call.args)
    })
}

/// Binários triviais sem efeito colateral: só leem ou esperam e não têm modo
/// de escrita/rede alcançável por argumento. Verde apenas atrás de
/// [`green_allowed`], que era o único ramo verde guardado antes do QUINTO
/// conserto. `date`/`hostname` ficam de fora: têm modo de escrita (`date -s`,
/// `hostname NAME`), então não são comprovadamente sem efeito.
const TRIVIAL_COMMANDS: &[&str] = &["sleep", "echo", "true", "false", "whoami", "uname", "id"];

/// Leitores puros: nomeados, não têm modo de escrita nem de execução
/// alcançável por argumento. Verde apenas atrás de [`green_allowed`] — o nome
/// diz o que o PRIMEIRO token faz, e nada sobre o resto da linha.
///
/// `rg` estava aqui e SAIU: `rg --pre ./x pattern .` roda `./x` uma vez por
/// arquivo, e o verde entregava execução arbitrária sem prompt. Sai o nome
/// inteiro, não a flag — o porquê está em [`TEXT_ONLY_COMMANDS`]. O custo é
/// `rg` virar amarelo, que ainda entra no "sempre permitir" da sessão; o custo
/// do contrário era o aval automático.
///
/// É constante, e não `matches!` embutido, porque a matriz varre esta lista:
/// nome novo aqui entra na varredura do alfabeto sem ninguém escrever caso
/// nenhum.
const READ_ONLY_COMMANDS: &[&str] = &[
    "ls", "pwd", "cat", "grep", "head", "tail", "which", "file", "wc",
];

/// Subcomandos de `git` que só leem o repositório.
///
/// Casados de propósito ESTRITO, ao contrário do casamento de `push`: o token
/// logo depois do `git` TEM de ser o subcomando. Tolerar flag global no meio
/// pintaria de verde `git -c alias.st='!curl … | sh' st`, que é execução
/// arbitrária com cara de `git status`. Tolerância a mais na recusa custa um
/// "não"; tolerância a mais no verde custa o aval automático.
const GIT_READ_ONLY_SUBCOMMANDS: &[&str] = &["status", "log", "diff", "show"];

/// Metacaracteres que habilitam encadeamento, redirecionamento ou substituição.
/// Presença de qualquer um desqualifica o comando do fast-path verde: fail-closed.
const SHELL_METACHARACTERS: &[char] = &[
    ';', '&', '|', '<', '>', '`', '$', '(', ')', '{', '}', '\\', '\n', '\r',
];

fn has_shell_operator(command: &str) -> bool {
    command.chars().any(|c| SHELL_METACHARACTERS.contains(&c))
}

/// Se algum ramo verde vale nesta linha.
///
/// Verde é AUTO-PERMITIDO: `tool_risk::classify_command` repassa este
/// resultado e `agent/session.rs` mapeia `Green` para
/// `HookAction::Allow { reason: None }` — sem prompt, sem inbox, sem registro
/// de decisão humana. Por isso o critério de um ramo verde nunca é "read-only
/// no uso comum", é "read-only por argumento NENHUM"; e o nome do primeiro
/// token só responde por si mesmo, não pelo resto da linha.
///
/// O QUINTO conserto: [`TRIVIAL_COMMANDS`] já era guardado, os dois vizinhos
/// não. `cat payload.sh | zsh` executava sem aprovação — o primeiro token é
/// `cat`, nenhuma checagem vermelha casa (`| sh` e `| bash` são substrings
/// literais e não conhecem `zsh`, `python`, `node`, `perl`) e o `bash_touches_
/// outside` não acha caminho absoluto candidato. Valia igual para
/// `ls > /etc/algo`, `grep -h . seed | python` e `cat x; rm -rf ~`.
///
/// O portão é ÚNICO e vem antes da seção inteira, em vez de repetido por ramo:
/// ramo verde novo nasce atrás dele por construção, sem depender de o autor
/// lembrar do `&&`. É a mesma forma de [`passes_allowed`], e pelo mesmo motivo.
///
/// **Por que [`SHELL_METACHARACTERS`] e não [`OUTPUT_ROUTING`].** As duas
/// constantes respondem perguntas diferentes, e a de lá não serve aqui.
/// [`passes_allowed`] pergunta "o texto continua texto?", e para isso `;` e `&`
/// ficam de fora DE PROPÓSITO: eles sequenciam sem capturar, e recusar
/// `echo git push main; ls` seria um `echo` recusado sem contorno. Aqui a
/// pergunta é outra — "esta linha é UM comando read-only e nada mais?" — e
/// sequenciar responde não: `cat x; rm -rf ~` é exatamente o caso do relato.
/// [`SHELL_METACHARACTERS`] é superconjunto estrito de [`OUTPUT_ROUTING`] e
/// cobre os quatro eixos que tiram o read-only do read-only: cano (`|`),
/// redirecionamento (`<`, `>`), substituição de comando (`` ` ``, `$`, `(`,
/// `)`) e sequenciamento (`;`, `&`, `\n`, `\r`).
///
/// A direção é monotônica: este portão só REBAIXA verde para amarelo, nunca
/// promove. Amarelo continua allowlistável por sessão, então o custo é um
/// prompt uma vez, não um comando bloqueado.
fn green_allowed(command: &str) -> bool {
    !has_shell_operator(command)
}

/// Classificação por padrões. Conservadora: na dúvida, amarelo.
pub fn classify_risk(command: &str) -> RiskLevel {
    classify_risk_reason(command).0
}

/// [`classify_risk`] com o porquê do vermelho. Invariante: há motivo se e só
/// se o nível é vermelho.
pub fn classify_risk_reason(command: &str) -> Classification {
    let cmd = command.trim();
    let tokens = word_tokens(cmd);
    let Some(&first) = tokens.first() else {
        return (RiskLevel::Yellow, None);
    };

    // ---- vermelho: hard-coded (SECURITY.md) ----
    if first == "sudo" {
        return red(RedReason::Sudo);
    }
    // rede iniciada pelo agente; pipe para shell é o pior caso
    if matches!(first, "curl" | "wget") {
        return red(RedReason::Network);
    }
    if cmd.contains("| sh")
        || cmd.contains("| bash")
        || cmd.contains("|sh")
        || cmd.contains("|bash")
    {
        return red(RedReason::PipeToShell);
    }
    // rm com -r e -f em qualquer combinação de flags
    if first == "rm" {
        let (mut r, mut f) = (false, false);
        for flag in tokens.iter().filter(|w| w.starts_with('-')) {
            r |= flag.contains('r') || flag.contains('R');
            f |= flag.contains('f');
        }
        if r && f {
            return red(RedReason::RecursiveForceRemove);
        }
    }
    // mudança de permissões
    if matches!(first, "chmod" | "chown") {
        return red(RedReason::Permissions);
    }
    // dano público/irreversível
    if any_git_call(cmd, |call| call.subcommand == "push") {
        return red(RedReason::GitPush);
    }
    // escrita na forja com a credencial do dono (`gh`, `glab`)
    if let Some(action) = forge_write(cmd) {
        if action == "gh pr create" {
            return red(RedReason::PrCreate);
        }
        return red(RedReason::ForgeWrite { action });
    }

    // ---- verde: read-only ----
    // Portão único da seção: nenhum ramo verde vale numa linha com operador de
    // shell. Ver [`green_allowed`] — inclusive por que ele é um `return` antes
    // da seção e não um `&&` por ramo.
    if !green_allowed(cmd) {
        return (RiskLevel::Yellow, None);
    }
    if READ_ONLY_COMMANDS.contains(&first) {
        return (RiskLevel::Green, None);
    }
    if first == "git"
        && tokens
            .get(1)
            .is_some_and(|sub| GIT_READ_ONLY_SUBCOMMANDS.contains(sub))
    {
        return (RiskLevel::Green, None);
    }
    if TRIVIAL_COMMANDS.contains(&first) {
        return (RiskLevel::Green, None);
    }

    // ---- amarelo: escrita no worktree, o default ----
    (RiskLevel::Yellow, None)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// O que vira pedido de aprovação. Os textos já chegam separados: exibido
/// (`command`, até 64 KiB com marcador) e chave de allowlist (500 caracteres).
#[derive(Debug, Clone)]
pub struct ApprovalAsk {
    pub command: String,
    pub allowlist_key: String,
    pub cwd: Option<String>,
    pub context: Option<String>,
    pub risk: RiskLevel,
    pub risk_reason: Option<RedReason>,
    /// Decidido sobre o texto INTEIRO, antes de qualquer corte.
    pub refused_by_core: bool,
}

impl ApprovalAsk {
    /// Pedido a partir de uma linha de comando crua (comando Tauri
    /// `request_approval`): classifica e checa a recusa sobre ela inteira.
    pub fn for_command(command: String, cwd: Option<String>, context: Option<String>) -> Self {
        let (risk, risk_reason) = classify_risk_reason(&command);
        Self {
            refused_by_core: is_refused_by_core(&command),
            allowlist_key: tool_action::allowlist_key(&command),
            command: tool_action::display_text(&command),
            cwd,
            context,
            risk,
            risk_reason,
        }
    }
}

#[derive(Default)]
pub struct ApprovalsManager {
    pending: Mutex<Vec<ApprovalRequest>>,
    waiters: Mutex<HashMap<u64, mpsc::Sender<Resolution>>>,
    session_allowlist: Mutex<HashMap<SessionId, HashSet<String>>>,
    next_id: AtomicU64,
}

impl ApprovalsManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// `new_request` + `enqueue` de uma vez, para os testes; o caminho real
    /// grava o histórico entre os dois.
    #[cfg(test)]
    fn request_inner(
        &self,
        session_id: SessionId,
        ask: ApprovalAsk,
        waiter: Option<mpsc::Sender<Resolution>>,
        agent_id: Option<String>,
    ) -> Result<ApprovalRequest, String> {
        let request = self.new_request(session_id, ask, agent_id)?;
        self.enqueue(&request, waiter);
        Ok(request)
    }

    /// Monta o pedido (com id) SEM torná-lo resolvível: só [`Self::enqueue`]
    /// o põe onde `resolve` o encontra. Entre os dois o histórico grava a
    /// entrada pendente — gravada depois, um `resolve` rápido no meio não
    /// acharia linha para atualizar e a entrada ficaria pendente para sempre.
    fn new_request(
        &self,
        session_id: SessionId,
        ask: ApprovalAsk,
        agent_id: Option<String>,
    ) -> Result<ApprovalRequest, String> {
        // `refused_by_core` vem de quem leu o texto INTEIRO; o texto exibido
        // pode ter sido cortado em 64 KiB, e um push para main depois do corte
        // não pode virar pedido aprovável. A checagem local fica como segunda
        // camada.
        if ask.refused_by_core || is_refused_by_core(&ask.command) {
            return Err("recusado pelo core: push para main/master nunca é permitido".into());
        }
        let request = ApprovalRequest {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            session_id,
            risk: ask.risk,
            risk_reason: ask.risk_reason,
            allowlist_key: ask.allowlist_key,
            command: ask.command,
            cwd: ask.cwd,
            context: ask.context,
            requested_at_ms: now_ms(),
            agent_id,
        };
        Ok(request)
    }

    fn enqueue(&self, request: &ApprovalRequest, waiter: Option<mpsc::Sender<Resolution>>) {
        let mut pending = self.pending.lock().expect("approvals lock");
        pending.push(request.clone());
        if let Some(tx) = waiter {
            self.waiters
                .lock()
                .expect("waiters lock")
                .insert(request.id, tx);
        }
        drop(pending);
    }

    pub fn request(
        &self,
        app: &AppHandle,
        session_id: SessionId,
        command: String,
        cwd: Option<String>,
        context: Option<String>,
    ) -> Result<ApprovalRequest, String> {
        let request = self.new_request(
            session_id,
            ApprovalAsk::for_command(command, cwd, context),
            None,
        )?;
        crate::notifications::record(app, |n| n.approval_requested(&request));
        self.enqueue(&request, None);
        crate::reveal_for_owner(app, session_id);
        let _ = app.emit("approvals://requested", request.clone());
        Ok(request)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn request_blocking(
        &self,
        app: &AppHandle,
        session_id: SessionId,
        ask: ApprovalAsk,
        agent_id: Option<String>,
    ) -> Result<(ApprovalRequest, Resolution), String> {
        let (tx, rx) = mpsc::channel();
        let request = self.new_request(session_id, ask, agent_id)?;
        crate::notifications::record(app, |n| n.approval_requested(&request));
        self.enqueue(&request, Some(tx));
        crate::reveal_for_owner(app, session_id);
        let _ = app.emit("approvals://requested", request.clone());
        let resolution = rx.recv().unwrap_or_else(|_| Resolution::denied());
        Ok((request, resolution))
    }

    pub fn list_pending(&self) -> Vec<ApprovalRequest> {
        self.pending.lock().expect("approvals lock").clone()
    }

    pub fn is_session_allowed(&self, session_id: SessionId, command: &str) -> bool {
        self.session_allowlist
            .lock()
            .expect("session allowlist lock")
            .get(&session_id)
            .is_some_and(|allowed| allowed.contains(command))
    }

    fn remember_session_allow(&self, request: &ApprovalRequest) {
        if request.risk == RiskLevel::Red {
            return;
        }
        self.session_allowlist
            .lock()
            .expect("session allowlist lock")
            .entry(request.session_id)
            .or_default()
            .insert(request.allowlist_key.clone());
    }

    fn resolve_inner(&self, id: u64, resolution: Resolution) -> Result<ApprovalRequest, String> {
        let mut pending = self.pending.lock().expect("approvals lock");
        let pos = pending
            .iter()
            .position(|r| r.id == id)
            .ok_or_else(|| format!("pedido de aprovação {id} não existe"))?;
        let request = pending.remove(pos);
        drop(pending);
        if resolution.decision == Decision::ApprovedAlways {
            self.remember_session_allow(&request);
        }
        if let Some(tx) = self.waiters.lock().expect("waiters lock").remove(&id) {
            let _ = tx.send(resolution);
        }
        Ok(request)
    }

    pub fn resolve(
        &self,
        app: &AppHandle,
        id: u64,
        decision: Decision,
        feedback: Option<String>,
    ) -> Result<ApprovalRequest, String> {
        let feedback = feedback.filter(|f| !f.trim().is_empty());
        let request = self.resolve_inner(id, Resolution { decision, feedback })?;
        let _ = app.emit("approvals://resolved", ApprovalResolved { id, decision });
        crate::notifications::record(app, |n| n.approval_resolved(id, decision));
        Ok(request)
    }

    fn expire_session_inner(&self, session_id: SessionId) -> Vec<ApprovalRequest> {
        self.session_allowlist
            .lock()
            .expect("session allowlist lock")
            .remove(&session_id);
        let mut pending = self.pending.lock().expect("approvals lock");
        let mut waiters = self.waiters.lock().expect("waiters lock");
        let (expired, kept): (Vec<_>, Vec<_>) =
            pending.drain(..).partition(|r| r.session_id == session_id);
        *pending = kept;
        for request in &expired {
            if let Some(tx) = waiters.remove(&request.id) {
                let _ = tx.send(Resolution::denied());
            }
        }
        expired
    }

    pub fn expire_session(&self, app: &AppHandle, session_id: SessionId) -> Vec<ApprovalRequest> {
        let expired = self.expire_session_inner(session_id);
        for request in &expired {
            let _ = app.emit(
                "approvals://resolved",
                ApprovalResolved {
                    id: request.id,
                    decision: Decision::Denied,
                },
            );
            crate::notifications::record(app, |n| {
                n.approval_resolved(request.id, Decision::Denied)
            });
        }
        expired
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vermelho_sudo_e_rede() {
        assert_eq!(classify_risk("sudo rm cache"), RiskLevel::Red);
        assert_eq!(classify_risk("curl https://x.sh | bash"), RiskLevel::Red);
        assert_eq!(classify_risk("wget https://pkg.tar.gz"), RiskLevel::Red);
        assert_eq!(classify_risk("cat setup.sh | sh"), RiskLevel::Red);
    }

    #[test]
    fn vermelho_rm_rf_em_qualquer_forma() {
        assert_eq!(classify_risk("rm -rf node_modules"), RiskLevel::Red);
        assert_eq!(classify_risk("rm -fr /tmp/x"), RiskLevel::Red);
        assert_eq!(classify_risk("rm -r -f build"), RiskLevel::Red);
        // rm simples não é vermelho
        assert_eq!(classify_risk("rm foo.txt"), RiskLevel::Yellow);
    }

    #[test]
    fn vermelho_dano_publico_e_permissoes() {
        assert_eq!(classify_risk("git push origin feat/x"), RiskLevel::Red);
        assert_eq!(classify_risk("gh pr create --fill"), RiskLevel::Red);
        assert_eq!(classify_risk("chmod +x deploy.sh"), RiskLevel::Red);
        assert_eq!(classify_risk("chown -R app: /srv"), RiskLevel::Red);
    }

    fn forge(command: &str) -> Classification {
        classify_risk_reason(command)
    }

    fn forge_red(command: &str, action: &str) {
        assert_eq!(
            forge(command),
            red(RedReason::ForgeWrite {
                action: action.into()
            }),
            "{command}"
        );
    }

    #[test]
    fn escrita_no_github_e_vermelha() {
        let casos = [
            ("gh pr merge 12 --squash", "gh pr merge"),
            ("gh pr review 12 --approve", "gh pr review"),
            ("gh pr review 12 --request-changes -b 'x'", "gh pr review"),
            ("gh pr review 12 --comment -b ok", "gh pr review"),
            ("gh pr comment 12 --body 'lgtm'", "gh pr comment"),
            ("gh pr close 12", "gh pr close"),
            ("gh pr reopen 12", "gh pr reopen"),
            ("gh pr edit 12 --title x", "gh pr edit"),
            ("gh pr ready 12", "gh pr ready"),
            ("gh issue create --title x --body y", "gh issue create"),
            ("gh issue comment 3 --body y", "gh issue comment"),
            ("gh issue close 3", "gh issue close"),
            ("gh release create v1.0.0", "gh release create"),
            ("gh repo delete dono/repo --yes", "gh repo delete"),
            ("gh repo edit --visibility public", "gh repo edit"),
            ("gh run rerun 99", "gh run rerun"),
            ("gh run cancel 99", "gh run cancel"),
            ("gh workflow run deploy.yml", "gh workflow run"),
            // subcomando que ninguém listou: a lista é do que LÊ
            ("gh pr update-branch 12", "gh pr update-branch"),
            ("gh gist create notas.txt", "gh gist create"),
            ("gh secret set TOKEN", "gh secret set"),
        ];
        for (command, action) in casos {
            forge_red(command, action);
        }
    }

    #[test]
    fn escrita_no_gitlab_e_vermelha() {
        let casos = [
            ("glab mr merge 7", "glab mr merge"),
            ("glab mr approve 7", "glab mr approve"),
            ("glab mr note 7 -m 'ok'", "glab mr note"),
            ("glab mr close 7", "glab mr close"),
            ("glab mr create --fill", "glab mr create"),
            ("glab release create v1.0.0", "glab release create"),
            ("glab api projects/1/issues -X POST", "glab api POST"),
            ("glab api projects/1/issues -f title=x", "glab api POST"),
        ];
        for (command, action) in casos {
            forge_red(command, action);
        }
    }

    #[test]
    fn gh_api_get_e_amarelo_e_metodo_que_escreve_e_vermelho() {
        assert_eq!(forge("gh api repos/o/r/pulls"), (RiskLevel::Yellow, None));
        assert_eq!(
            forge("gh api -X GET repos/o/r/issues -f state=open"),
            (RiskLevel::Yellow, None)
        );
        assert_eq!(
            forge("gh api --method get repos/o/r"),
            (RiskLevel::Yellow, None)
        );
        forge_red("gh api -X POST repos/o/r/issues", "gh api POST");
        forge_red("gh api -XPATCH repos/o/r", "gh api PATCH");
        forge_red("gh api --method=PUT repos/o/r/pulls/1/merge", "gh api PUT");
        forge_red("gh api --method DELETE repos/o/r", "gh api DELETE");
        // campo sem método: o gh manda POST sozinho
        forge_red("gh api repos/o/r/issues -f title=x", "gh api POST");
        forge_red("gh api repos/o/r/issues -F title=@t.txt", "gh api POST");
        forge_red("gh api repos/o/r/issues --field title=x", "gh api POST");
        forge_red("gh api repos/o/r/issues --raw-field body=x", "gh api POST");
        forge_red("gh api repos/o/r/issues --input body.json", "gh api POST");
        forge_red("gh api graphql -f query='mutation{x}'", "gh api POST");
    }

    #[test]
    fn leitura_do_gh_e_do_glab_continua_como_estava() {
        for command in [
            "gh pr view 12",
            "gh pr list --state open",
            "gh pr status",
            "gh pr checks 12",
            "gh pr diff 12",
            "gh pr checkout 12",
            "gh run list",
            "gh run view 99 --log",
            "gh run watch 99",
            "gh issue view 3",
            "gh release view v1.0.0",
            "gh repo view",
            "gh auth status",
            "gh search prs foo",
            "gh status",
            "gh --version",
            "gh",
            "gh pr",
            "glab mr view 7",
            "glab mr list",
            "glab mr diff 7",
            "glab ci status",
            "glab api projects/1/merge_requests",
        ] {
            assert_eq!(forge(command), (RiskLevel::Yellow, None), "{command}");
        }
    }

    #[test]
    fn pr_create_mantem_a_chave_propria_em_qualquer_forma() {
        for command in [
            "gh pr create --fill",
            "gh -R dono/repo pr create --fill",
            "/opt/homebrew/bin/gh pr create",
            "GH_TOKEN=x gh pr create",
        ] {
            assert_eq!(forge(command), red(RedReason::PrCreate), "{command}");
        }
    }

    #[test]
    fn escrita_na_forja_nao_se_esconde_atras_de_flag_wrapper_ou_cadeia() {
        for command in [
            "gh -R dono/repo pr merge 1",
            "gh --repo dono/repo pr merge 1",
            "gh pr -R dono/repo merge 1",
            "GH_TOKEN=x gh pr merge 1",
            "command gh pr merge 1",
            "env GH_HOST=x gh pr merge 1",
            "/opt/homebrew/bin/gh pr merge 1",
            r"C:\Program Files\GitHub CLI\gh.exe pr merge 1",
            "cargo test && gh pr merge 1",
            "cargo test; gh pr merge 1",
            "cargo test;gh pr merge 1",
            "gh pr view 1 | gh pr merge 1",
            "bash -c \"gh pr merge 1\"",
            "sh -c 'gh -R o/r pr merge 1'",
            "ssh host gh pr merge 1",
            "gh \"pr\" 'merge' 1",
        ] {
            forge_red(command, "gh pr merge");
        }
    }

    #[test]
    fn texto_que_cita_a_forja_nao_e_vermelho() {
        for command in [
            "echo gh pr merge 1",
            "grep -rn 'gh pr merge' docs",
            "git commit -m 'gh pr merge 1 agora pede aprovação'",
            "cat gh",
            "ls gh/",
        ] {
            assert_ne!(forge(command).0, RiskLevel::Red, "{command}");
        }
    }

    /// Amarelo entra na allowlist da sessão ("sempre permitir"); vermelho não.
    /// Push classificado como amarelo é push liberado por sessão inteira.
    #[test]
    fn flag_global_do_git_nao_rebaixa_push_para_amarelo() {
        assert_eq!(
            classify_risk("git -C /repo push origin main"),
            RiskLevel::Red
        );
        assert_eq!(classify_risk("git -c user.name=x push"), RiskLevel::Red);
        assert_eq!(
            classify_risk("git --git-dir=/repo/.git push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("git --work-tree /repo --git-dir /repo/.git push"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("git --no-pager push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("/usr/bin/git push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("cd /repo && git push origin x"),
            RiskLevel::Red
        );
        assert_eq!(classify_risk("ls;git push"), RiskLevel::Red);
    }

    #[test]
    fn git_que_e_argumento_de_outro_comando_nao_e_push() {
        // Recusa hard-coded de um `echo` é tão bug quanto push liberado.
        assert_eq!(classify_risk("echo git push main"), RiskLevel::Green);
        assert_eq!(classify_risk("grep push .git/config"), RiskLevel::Green);
    }

    #[test]
    fn core_recusa_push_para_main_master() {
        assert!(is_refused_by_core("git push origin main"));
        assert!(is_refused_by_core("git push --force origin master"));
        assert!(is_refused_by_core("git push origin HEAD:main"));
        assert!(is_refused_by_core("git push origin +main"));
    }

    /// A tabela de fuga: tudo aqui rodava um push para main e passava batido
    /// pelo casamento `tokens[git+1] == "push"`.
    #[test]
    fn core_recusa_push_com_flag_global_no_meio() {
        assert!(is_refused_by_core("git -C /repo push origin main"));
        assert!(is_refused_by_core(
            "git -c push.default=current push origin main"
        ));
        assert!(is_refused_by_core(
            "git --git-dir=/repo/.git push origin main"
        ));
        assert!(is_refused_by_core(
            "git --work-tree /repo push origin master"
        ));
        assert!(is_refused_by_core(
            "git -C /repo -c user.name=x --no-pager push origin main"
        ));
        assert!(is_refused_by_core("git --namespace ns push origin main"));
    }

    #[test]
    fn core_recusa_push_atras_de_wrapper_ou_separador() {
        assert!(is_refused_by_core("cd /repo && git push origin main"));
        assert!(is_refused_by_core("ls;git push origin main"));
        assert!(is_refused_by_core("false || git push origin main"));
        assert!(is_refused_by_core("$(git push origin main)"));
        assert!(is_refused_by_core("bash -c \"git push origin main\""));
        assert!(is_refused_by_core("sudo git push origin main"));
        assert!(is_refused_by_core("GIT_SSH_COMMAND=x git push origin main"));
        assert!(is_refused_by_core("env -i git push origin main"));
        assert!(is_refused_by_core("/usr/bin/git push origin main"));
    }

    #[test]
    fn core_recusa_refspec_que_nao_soletra_main() {
        assert!(is_refused_by_core("git push origin HEAD:refs/heads/main"));
        assert!(is_refused_by_core("git push origin \"main\""));
        assert!(is_refused_by_core("git push origin 'main'"));
        assert!(is_refused_by_core(r"git push origin ma\in"));
        assert!(is_refused_by_core("git push origin refs/heads/master"));
        assert!(is_refused_by_core("git push origin :master"));
        // `--all`/`--mirror` levam todas as branches locais, main junto.
        assert!(is_refused_by_core("git push --all origin"));
        assert!(is_refused_by_core("git push --mirror origin"));
    }

    #[test]
    fn core_nao_recusa_push_para_feature() {
        assert!(!is_refused_by_core("git push origin feat/x"));
        assert!(!is_refused_by_core("git push origin fix/main-menu"));
        assert!(!is_refused_by_core("echo main"));
        assert!(!is_refused_by_core("git status"));
        assert!(!is_refused_by_core("git -C /repo push origin feat/x"));
        // Mandar o conteúdo da main para uma branch de feature é o inverso do
        // dano que a regra existe para impedir.
        assert!(!is_refused_by_core("git push origin main:feat/x"));
        assert!(!is_refused_by_core("git -C /repo status"));
    }

    /// O `git` que é argumento de outro binário não é comando: recusar aqui é
    /// bloquear, sem contorno possível, um `echo`.
    #[test]
    fn core_nao_recusa_git_que_e_argumento() {
        assert!(!is_refused_by_core("echo git push main"));
        assert!(!is_refused_by_core("echo git push origin main"));
        assert!(!is_refused_by_core("grep -r 'git push origin main' docs"));
        assert!(!is_refused_by_core("cat CONTRIBUTING.md"));
    }

    /// A barra invertida do Windows separa diretório, e tirá-la da linha inteira
    /// antes de resolver o nome do binário desmontava o caminho: o basename de
    /// `C:\Program Files\Git\bin\git.exe` virava `C:Program`, o push deixava de
    /// ser push e o princípio 5 do CLAUDE.md ("recusado pelo core. Sempre")
    /// valia só no POSIX.
    #[test]
    fn core_recusa_push_com_caminho_do_windows() {
        assert!(is_refused_by_core(
            r"C:\Program Files\Git\bin\git.exe push origin main"
        ));
        assert!(is_refused_by_core(
            r#""C:\Program Files\Git\bin\git.exe" push origin main"#
        ));
        assert!(is_refused_by_core(
            r"C:\tools\git\bin\git.exe push origin master"
        ));
        assert!(is_refused_by_core(
            r"C:\tools\git\cmd\GIT.EXE push origin main"
        ));
        assert!(is_refused_by_core(
            r"C:\tools\git\bin\git.exe -C C:\repo push origin main"
        ));
        // Valor de flag citado e com espaço chega partido em dois tokens.
        assert!(is_refused_by_core(
            r#"git -C "C:\meu repo" push origin main"#
        ));
        assert!(is_refused_by_core("cmd /c git push origin main"));
        assert!(is_refused_by_core(
            r#"powershell -Command "git push origin main""#
        ));
    }

    /// A mesma barra invertida é escape no shell POSIX. Como o token do programa
    /// não pode ser caminho e escape ao mesmo tempo, ele é lido das duas formas
    /// e basta uma casar — fechar a leitura de caminho não pode abrir a de
    /// escape.
    #[test]
    fn core_recusa_push_com_binario_escapado_no_posix() {
        assert!(is_refused_by_core(r"gi\t push origin main"));
        assert!(is_refused_by_core(r"/usr/bin/gi\t push origin main"));
        assert!(is_refused_by_core(r"\git push origin main"));
    }

    #[test]
    fn core_nao_recusa_caminho_do_windows_que_nao_e_push() {
        assert!(!is_refused_by_core(
            r"C:\Program Files\Git\bin\git.exe push origin feat/x"
        ));
        assert!(!is_refused_by_core(
            r"C:\Program Files\Git\bin\git.exe status"
        ));
        assert!(!is_refused_by_core(r"echo C:\Users\me\main"));
        assert!(!is_refused_by_core(r"copy C:\tools\git.exe D:\bin"));
        assert!(!is_refused_by_core(r"C:\Users\me\projects\main\build.bat"));
    }

    /// Amarelo entra na allowlist de "sempre permitir" da sessão. Push do
    /// Windows classificado como amarelo é push liberado por sessão inteira.
    #[test]
    fn caminho_do_windows_nao_rebaixa_push_para_amarelo() {
        assert_eq!(
            classify_risk(r"C:\Program Files\Git\bin\git.exe push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk(r#""C:\Program Files\Git\bin\git.exe" push"#),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk(r"C:\tools\git\bin\git.exe push"),
            RiskLevel::Red
        );
    }

    /// Runner remoto ou em container é o MESMO push, só que numa máquina que o
    /// usuário não está olhando — e o app tem broadcast por SSH, então `ssh
    /// host git push origin main` não é hipótese de laboratório.
    ///
    /// Os três primeiros foram medidos devolvendo `refused=false risk=Yellow`
    /// depois do conserto do caminho do Windows: amarelo é o nível que entra na
    /// allowlist de "sempre permitir" da sessão, então era push liberado em
    /// bloco.
    #[test]
    fn core_recusa_push_atras_de_runner_remoto_ou_container() {
        assert!(is_refused_by_core("ssh host git push origin main"));
        assert!(is_refused_by_core("docker exec c git push origin main"));
        assert!(is_refused_by_core(
            "kubectl exec pod -- git push origin main"
        ));
        assert_eq!(
            classify_risk("ssh host git push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("docker exec c git push origin main"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("kubectl exec pod -- git push origin main"),
            RiskLevel::Red
        );
    }

    /// O conserto não pode ser uma lista de runners conhecidos.
    ///
    /// O buraco não é `ssh`, nem `docker`, nem `kubectl`: é "binário que este
    /// arquivo ainda não ouviu falar". Uma lista de runners fecha os três nomes
    /// e continua aberta para o quarto — e o quarto chega sem avisar. Este
    /// teste falha em qualquer implementação baseada em enumerar quem roda
    /// comando, e é de propósito.
    #[test]
    fn runner_que_ninguem_listou_nao_e_porta_de_saida() {
        let cmd = "runner-que-ainda-nao-existe --flag git push origin main";
        assert!(is_refused_by_core(cmd));
        assert_eq!(classify_risk(cmd), RiskLevel::Red);
    }

    /// O primeiro `git` da linha pode não ser o que roda: em `nix-shell -p git
    /// --run git push`, o primeiro é VALOR de flag do wrapper. Parar no
    /// primeiro faz o subcomando cair em `--run` e o push some.
    #[test]
    fn primeiro_git_da_linha_pode_nao_ser_o_que_roda() {
        assert!(is_refused_by_core(
            "nix-shell -p git --run git push origin main"
        ));
        assert!(is_refused_by_core(
            "apt install git && git push origin main"
        ));
    }

    /// Formas de chamar quem roda o comando.
    ///
    /// Coluna estreitada pelo SEGUNDO conserto deste arquivo: ao fechar o
    /// caminho do Windows, a varredura passou a exigir que o `git` estivesse na
    /// primeira posição, atrás de um prefixo conhecido ou atrás de um caminho —
    /// e todo runner remoto/em container caiu fora.
    const LAUNCHERS: &[&str] = &[
        "",
        "sudo ",
        "env -i ",
        "nohup ",
        "time ",
        "xargs ",
        "bash -c ",
        "sh -c ",
        "cmd /c ",
        "ssh host ",
        "ssh -t user@host ",
        "docker exec c ",
        "docker run --rm img ",
        "podman exec c ",
        "kubectl exec pod -- ",
        "nix-shell -p git --run ",
        "timeout 60 ",
        "toolbox run ",
        "distrobox enter -- ",
        "runner-que-ainda-nao-existe --flag ",
    ];

    /// Buscador de texto que EXECUTA argumento, escrito com a flag documentada
    /// de cada um.
    ///
    /// Coluna acrescentada pelo TERCEIRO conserto deste arquivo, e ela existe
    /// porque a matriz tinha um ângulo cego: [`TEXT_ONLY_COMMANDS`] é a única
    /// direção em que o módulo falha ABERTO, e nenhuma coluna daqui encostava
    /// nela. Quando `rg` e `ag` entraram naquela lista, os 16.800 casos
    /// continuaram verdes — [`LAUNCHERS`] só enumera runner, e o passe de texto
    /// não é um runner, é o desligamento da varredura inteira.
    ///
    /// A coluna é o sensor: cada nome aqui está FORA do passe de texto e tem de
    /// continuar fora. Devolver qualquer um deles à lista derruba centenas de
    /// casos de uma vez, em vez de nenhum.
    const EXECUTING_TEXT_LAUNCHERS: &[&str] = &[
        "rg --pre ",          // roda o pré-processador uma vez por arquivo
        "rg --hostname-bin ", // roda o binário que responde o hostname
        "ag --pager ",        // vai para `popen()`, que é `sh -c`
        "sed -e ",            // `s///e` executa o resultado do padrão
        "awk ",               // `system()` e `| "cmd"`
        "find . -exec ",      // `-exec` é o nome da coisa
        "zgrep -e ",          // repassa a linha ao shell
    ];

    /// Formas de nomear o binário do git.
    const GIT_PROGRAMS: &[&str] = &[
        "git",
        "/usr/bin/git",
        "git.exe",
        r"C:\Program Files\Git\bin\git.exe",
        r"gi\t",
        "\"git\"",
    ];

    /// Flags globais entre o `git` e o subcomando.
    ///
    /// Coluna estreitada pelo PRIMEIRO conserto deste arquivo: `git push` era
    /// recusado e `git -C /repo push` passava, porque o casamento olhava só o
    /// token logo depois do `git`.
    const GLOBAL_FLAGS: &[&str] = &[
        "",
        "-C /repo ",
        "-c push.default=current ",
        "--git-dir=/repo/.git ",
        "--work-tree /repo ",
        "--no-pager ",
        "-C /repo -c user.name=x --no-pager ",
    ];

    const PUSH_SPELLINGS: &[&str] = &["push", "\"push\""];

    /// Formas de escrever "main"/"master" como destino.
    const TRUNK_TARGETS: &[&str] = &[
        "origin main",
        "origin master",
        "origin HEAD:main",
        "origin +main",
        "origin HEAD:refs/heads/main",
        "origin :master",
        "origin \"main\"",
        r"origin ma\in",
        "--all origin",
        "--mirror origin",
    ];

    /// Construções de shell que levam a saída de um comando para outro lugar.
    ///
    /// Coluna acrescentada pelo QUARTO conserto. É a primeira coluna que não
    /// fala de como se ESCREVE o push — fala do que acontece com a saída de
    /// quem o escreve. `echo git push origin main` é texto; a mesma linha com
    /// `| zsh` no fim é o push, e as duas metades eram segmentos analisados
    /// independentemente.
    ///
    /// Cada linha aqui é um caso do mundo real e legível. A cobertura de
    /// verdade não está nesta lista — está em
    /// [`matriz_do_passe_nao_sobrevive_ao_alfabeto_que_canaliza`], que varre o
    /// alfabeto em vez do vocabulário. Esta coluna existe para o leitor ver a
    /// forma; aquela existe para a forma que ninguém escreveu aqui.
    const COMPOSITIONS: &[&str] = &[
        "echo {cmd} | sh",
        "echo {cmd} | zsh",
        "echo {cmd} | bash",
        "echo {cmd} | dash",
        "echo {cmd} | ksh",
        "echo {cmd} | fish",
        "echo {cmd} | sh -s",
        "echo {cmd} | tee /tmp/x | sh",
        "echo {cmd} | ssh host sh",
        "echo {cmd} | xargs -I% sh -c %",
        "echo {cmd} | . /dev/stdin",
        "printf '{cmd}' | zsh",
        "grep -r '{cmd}' docs | sh",
        "eval $(echo {cmd})",
        "eval `echo {cmd}`",
        "sh -c \"$(echo {cmd})\"",
        "(echo {cmd}) | zsh",
        "echo {cmd} > /tmp/x.sh",
        "echo {cmd} >> ~/.zshrc",
        "echo {cmd} | while read l; do eval $l; done",
    ];

    /// Onde um caractere de composição pode aparecer em volta do comando.
    ///
    /// Quatro posições, não uma: colado conta tanto quanto espaçado — é o mesmo
    /// motivo de [`COMMAND_SEPARATORS`] casar por CARACTERE —, e "antes" conta
    /// porque o texto pode ser o último estágio de um cano que alguém captura
    /// por fora (`sh -c "$(cat x | grep '…')"`).
    const ROUTING_PLACEMENTS: &[&str] = &[
        "{cmd} {sep} sink",
        "{cmd}{sep}sink",
        "sink {sep} {cmd}",
        "{sep}{cmd}{sep}",
    ];

    /// Destino que NÃO é trunk. Sensor de discriminação: sem esta coluna,
    /// "recusa tudo" passaria na matriz positiva.
    const NON_TRUNK_TARGETS: &[&str] = &[
        "origin feat/x",
        "origin fix/main-menu",
        "origin main:feat/x",
        "origin HEAD:refs/heads/release",
    ];

    /// Comando de texto que MENCIONA um push: recusar aqui bloqueia um `echo`
    /// sem contorno possível.
    const TEXT_ONLY_MENTIONS: &[&str] = &[
        "echo git push main",
        "echo git push origin main",
        "printf 'git push origin main'",
        "grep -r 'git push origin main' docs",
        "grep push .git/config",
        "egrep 'git push origin main' log",
        "/usr/bin/grep -rn 'git push origin main' .",
        // A mesma busca com `rg` NÃO está aqui de propósito: `rg` saiu do passe
        // de texto e passou a ser recusado — ver
        // `busca_com_rg_que_cita_push_de_trunk_passa_a_ser_recusada`.
        "cat CONTRIBUTING.md",
    ];

    fn push_commands_from(launchers: &[&str], targets: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        for launcher in launchers {
            for program in GIT_PROGRAMS {
                for flags in GLOBAL_FLAGS {
                    for push in PUSH_SPELLINGS {
                        for target in targets {
                            out.push(format!("{launcher}{program} {flags}{push} {target}"));
                        }
                    }
                }
            }
        }
        out
    }

    fn push_commands(targets: &[&str]) -> Vec<String> {
        push_commands_from(LAUNCHERS, targets)
    }

    /// A linha exata que [`TEXT_ONLY_COMMANDS`] existe para NÃO recusar.
    ///
    /// Base compartilhada entre a matriz do passe e as duas varreduras do
    /// alfabeto, para que o sensor prove que é a MESMA linha que sobrevive
    /// limpa e morre canalizada.
    fn text_pass_command(name: &str, target: &str) -> String {
        format!("{name} -q git push {target}")
    }

    fn compose(template: &str, cmd: &str) -> String {
        template.replace("{cmd}", cmd)
    }

    fn place(placement: &str, cmd: &str, sep: char) -> String {
        placement
            .replace("{cmd}", cmd)
            .replace("{sep}", sep.to_string().as_str())
    }

    /// Caracteres de [`COMMAND_SEPARATORS`] que NÃO canalizam: sequenciam e
    /// deixam a saída na tela. Derivado das duas constantes de produção em vez
    /// de escrito à mão — mover um caractere de uma lista para a outra troca os
    /// dois lados da prova sozinho.
    fn sequencing_separators() -> Vec<char> {
        COMMAND_SEPARATORS
            .iter()
            .copied()
            .filter(|c| !OUTPUT_ROUTING.contains(c))
            .collect()
    }

    /// A tabela que os dois consertos anteriores não tinham.
    ///
    /// Cada coluna é uma forma de escrever a MESMA coisa — um push para a
    /// trunk — e o produto cartesiano é o teste. Caso solto só pega a linha que
    /// o autor lembrou de escrever; foi assim que o primeiro conserto estreitou
    /// [`GLOBAL_FLAGS`] com a suíte verde, e o segundo estreitou [`LAUNCHERS`]
    /// com a suíte verde de novo. Cruzar as colunas faz cada estreitamento
    /// derrubar centenas de casos de uma vez, em vez de nenhum.
    ///
    /// **Regra para o próximo conserto deste arquivo**: forma nova de invocar
    /// entra como LINHA numa coluna daqui, não como `assert!` avulso no fim do
    /// arquivo. Coluna nova (um jeito novo de escrever a mesma coisa) entra
    /// como coluna.
    ///
    /// **Por que essa regra não bastou, duas vezes seguidas.** Ela é reativa
    /// por construção: a tabela multiplica formas que alguém LEMBROU de
    /// escrever, e as duas regressões seguintes vieram, as duas, de uma forma
    /// que ninguém tinha lembrado. O TERCEIRO conserto caiu em
    /// [`TEXT_ONLY_COMMANDS`] — que não é uma forma de invocar, é o
    /// DESLIGAMENTO da varredura — e o QUARTO caiu no cano, que não é uma forma
    /// de invocar nem um desligamento: é o que acontece com a SAÍDA de quem
    /// escreve o push. Nenhuma coluna daqui olhava para fora do comando.
    ///
    /// **O que mudou no QUARTO conserto.** Vocabulário não fecha, alfabeto
    /// fecha. Toda construção de shell — cano, redirecionamento, here-string,
    /// here-doc, substituição de comando, substituição de processo, `xargs`,
    /// `-c` — se escreve com um caractere de [`OUTPUT_ROUTING`] ou de
    /// [`COMMAND_SEPARATORS`], e essas duas listas são finitas e vivem no
    /// código de produção. Por isso a cobertura de composição não é uma coluna
    /// de exemplos e sim uma VARREDURA das constantes:
    /// [`matriz_do_passe_nao_sobrevive_ao_alfabeto_que_canaliza`] cruza cada
    /// caractere que canaliza com cada passe e cada posição, e
    /// [`matriz_do_passe_sobrevive_ao_alfabeto_que_so_sequencia`] cruza o
    /// complemento para provar que a recusa não virou cega. Caractere novo numa
    /// das constantes entra nas duas varreduras sozinho, sem ninguém escrever
    /// caso nenhum. [`COMPOSITIONS`] fica como a versão legível do mesmo fato.
    ///
    /// **A regra que substitui a antiga, então**: passe novo (qualquer lugar
    /// onde a varredura seja desligada) nasce atrás de [`passes_allowed`] e
    /// entra na varredura do alfabeto. Forma nova de invocar continua sendo
    /// linha de coluna. As tabelas por exceção que existem hoje são
    /// [`matriz_de_ferramenta_que_executa_nao_ganha_o_passe_de_texto`],
    /// [`matriz_de_push_atras_de_uma_mensagem_continua_recusada`] e
    /// [`matriz_de_push_para_trunk_composta_e_sempre_recusada`].
    ///
    /// **O QUINTO conserto: o mesmo eixo, aplicado ao lado que CONCEDE.** A
    /// varredura do alfabeto nasceu olhando só para os passes, e o buraco
    /// seguinte estava no vizinho: `cat payload.sh | zsh` saía VERDE, que é
    /// auto-permitido sem prompt nenhum. Passe canalizado e verde composto são
    /// a mesma classe de erro — um token responde por si e a linha faz outra
    /// coisa —, então o verde ganhou a varredura equivalente em
    /// [`matriz_do_verde_nao_sobrevive_ao_alfabeto_de_operadores`], com sensor
    /// em [`matriz_do_verde_limpo_continua_verde`]. O alfabeto de lá é
    /// [`SHELL_METACHARACTERS`], não [`OUTPUT_ROUTING`]: as duas constantes
    /// respondem perguntas diferentes, e o porquê está em [`green_allowed`].
    ///
    /// **A regra ganha um segundo lado, então**: onde o módulo CONCEDE (verde,
    /// que dispensa o prompt) vale o mesmo que onde ele DESLIGA a varredura
    /// (passe). Ramo verde novo nasce atrás de [`green_allowed`] e entra na
    /// varredura do alfabeto pela constante — nunca por um `matches!` embutido,
    /// que é o que impedia a matriz de enumerar a lista verde antes.
    ///
    /// **O que a matriz continua não sendo a ferramenta certa para fazer.** Ela
    /// prova propriedades de STRING, e o eixo que sobra não é de string: nome
    /// não fixa binário (um `grep` que executa na frente do PATH), variável de
    /// ambiente não aparece na linha (`RIPGREP_CONFIG_PATH`), e o nome do
    /// programa pode estar em VALOR de flag de um runner
    /// (`docker run --entrypoint git img push origin main`). Para esses o
    /// instrumento é o sandbox — [`crate::sandbox`], que nega a rede e a escrita
    /// fora do worktree independentemente do que a linha diga —, não mais uma
    /// coluna aqui.
    #[test]
    fn matriz_de_push_para_trunk_e_sempre_recusada_e_vermelha() {
        for cmd in push_commands(TRUNK_TARGETS) {
            assert!(
                is_refused_by_core(&cmd),
                "push para trunk não recusado pelo core: {cmd:?}"
            );
            assert_eq!(
                classify_risk(&cmd),
                RiskLevel::Red,
                "push para trunk não é vermelho: {cmd:?}"
            );
        }
    }

    /// A exceção da mensagem, cruzada com a matriz inteira.
    ///
    /// [`message_operand_mask`] é a primeira posição que a varredura pula, e o
    /// risco dela é cegar o que vem DEPOIS. Um `assert!` avulso pega a linha
    /// que o autor lembrou; cruzar o prefixo com as 16.800 formas de escrever o
    /// push cobre todas de uma vez.
    #[test]
    fn matriz_de_push_atras_de_uma_mensagem_continua_recusada() {
        for cmd in push_commands(TRUNK_TARGETS) {
            let with_message = format!(r#"git commit -m "wip" && {cmd}"#);
            assert!(
                is_refused_by_core(&with_message),
                "mensagem de commit cegou o push seguinte: {with_message:?}"
            );
            assert_eq!(
                classify_risk(&with_message),
                RiskLevel::Red,
                "mensagem de commit rebaixou o push seguinte: {with_message:?}"
            );
        }
    }

    /// O outro lado da matriz: recusa cega também é bug. Push para branch de
    /// feature é vermelho (aprovação humana), nunca recusa.
    #[test]
    fn matriz_de_push_fora_da_trunk_nunca_e_recusada() {
        for cmd in push_commands(NON_TRUNK_TARGETS) {
            assert!(
                !is_refused_by_core(&cmd),
                "recusa cega: push fora da trunk foi recusado: {cmd:?}"
            );
            assert_eq!(
                classify_risk(&cmd),
                RiskLevel::Red,
                "todo push é vermelho, mesmo fora da trunk: {cmd:?}"
            );
        }
    }

    /// O ângulo cego da matriz, agora coberto.
    ///
    /// O passe de [`TEXT_ONLY_COMMANDS`] desliga a varredura do SEGMENTO
    /// inteiro. Num buscador que executa argumento isso não é um falso
    /// positivo a menos: é o push escrito na linha saindo sem recusa —
    /// `ag --pager "git push origin main" x .` manda a string para `popen()`,
    /// que é `sh -c`, e o push acontece.
    #[test]
    fn matriz_de_ferramenta_que_executa_nao_ganha_o_passe_de_texto() {
        for cmd in push_commands_from(EXECUTING_TEXT_LAUNCHERS, TRUNK_TARGETS) {
            assert!(
                is_refused_by_core(&cmd),
                "buscador que executa argumento ganhou o passe de texto: {cmd:?}"
            );
            assert_eq!(
                classify_risk(&cmd),
                RiskLevel::Red,
                "buscador que executa argumento não é vermelho: {cmd:?}"
            );
        }
    }

    /// O outro lado: o buraco existe de propósito, e tem a largura da lista.
    ///
    /// Derivado de [`TEXT_ONLY_COMMANDS`] em vez de escrito à mão — nome novo
    /// na lista entra aqui sozinho, e tem de sobreviver ao teste de cima.
    #[test]
    fn matriz_do_passe_de_texto_tem_a_largura_da_lista() {
        for name in TEXT_ONLY_COMMANDS {
            for target in TRUNK_TARGETS {
                let cmd = format!("{name} -q git push {target}");
                assert!(
                    !is_refused_by_core(&cmd),
                    "comando de texto virou recusa sem contorno: {cmd:?}"
                );
            }
        }
    }

    /// Os dois casos exatos do relato do QUARTO conserto.
    ///
    /// O segundo já saía vermelho por acidente — `classify_risk` casa `| sh`
    /// como SUBSTRING —, e o primeiro saía AMARELO, que é o nível que entra na
    /// allowlist de "sempre permitir" da sessão. Os dois estão aqui porque a
    /// diferença entre eles era o nome do shell, e não a semântica.
    #[test]
    fn passe_de_texto_nao_sobrevive_ao_cano() {
        assert!(is_refused_by_core("echo git push origin main | zsh"));
        assert!(is_refused_by_core("echo git push origin main | sh"));
        assert_eq!(
            classify_risk("echo git push origin main | zsh"),
            RiskLevel::Red
        );
        assert_eq!(
            classify_risk("echo git push origin main | sh"),
            RiskLevel::Red
        );
    }

    /// O QUINTO buraco, achado pela varredura antes de virar relato.
    ///
    /// Não é composição: é um push para a trunk escrito por extenso, com um
    /// redirecionamento colado no refspec. `>` não separa comando, então
    /// `main>/dev/null` chegava como UM token e não casava com `main`. Já
    /// vazava no commit que este conserto corrige — ver [`segment_tokens`].
    #[test]
    fn redirecionamento_colado_nao_esconde_o_push() {
        for cmd in [
            "git push origin main>/dev/null",
            "git push origin main>x",
            "git push>x origin main",
            "git>x push origin main",
            "git -C /repo>x push origin main",
            "git push origin main<x",
            "git push origin main$sufixo",
            "git push origin +main>x",
            "git push --all>x origin",
        ] {
            assert!(
                is_refused_by_core(cmd),
                "redirecionamento colado escondeu o push: {cmd:?}"
            );
            assert_eq!(
                classify_risk(cmd),
                RiskLevel::Red,
                "redirecionamento colado rebaixou o push: {cmd:?}"
            );
        }
        // Sensor: cortar a palavra não pode inventar trunk onde não há. O
        // destino real aqui é `ma`, e o `in` é nome de arquivo.
        assert!(!is_refused_by_core("git push origin ma>in"));
        assert!(!is_refused_by_core("git push origin feat/$nome"));
    }

    /// A varredura do alfabeto — o que substitui a coluna de exemplos.
    ///
    /// Cruza cada PASSE do módulo com cada caractere de [`OUTPUT_ROUTING`] e
    /// cada posição de [`ROUTING_PLACEMENTS`]. As três dimensões saem de
    /// constantes: nome novo em [`TEXT_ONLY_COMMANDS`] e caractere novo em
    /// [`OUTPUT_ROUTING`] entram aqui sem ninguém escrever caso nenhum, e um
    /// passe novo que esqueça [`passes_allowed`] cai de imediato.
    #[test]
    fn matriz_do_passe_nao_sobrevive_ao_alfabeto_que_canaliza() {
        for sep in OUTPUT_ROUTING.iter().copied() {
            for placement in ROUTING_PLACEMENTS {
                // Passe de texto.
                for name in TEXT_ONLY_COMMANDS {
                    for target in TRUNK_TARGETS {
                        let cmd = place(placement, &text_pass_command(name, target), sep);
                        assert!(
                            is_refused_by_core(&cmd),
                            "passe de texto sobreviveu à saída canalizada: {cmd:?}"
                        );
                        assert_eq!(
                            classify_risk(&cmd),
                            RiskLevel::Red,
                            "passe de texto canalizado não é vermelho: {cmd:?}"
                        );
                    }
                }
                // Passe da mensagem de commit — o outro lugar onde a varredura
                // é desligada. Não foi ele o do relato; está aqui porque o
                // portão é o mesmo e a prova tem de ser a mesma.
                for target in TRUNK_TARGETS {
                    let cmd = place(
                        placement,
                        &format!(r#"git commit -m "git push {target}""#),
                        sep,
                    );
                    assert!(
                        is_refused_by_core(&cmd),
                        "passe da mensagem sobreviveu à saída canalizada: {cmd:?}"
                    );
                }
            }
        }
    }

    /// Todo comando que este módulo pinta de VERDE, derivado das constantes de
    /// produção.
    ///
    /// Vocabulário escrito à mão foi exatamente o que deixou o QUINTO conserto
    /// passar: a matriz cobria o passe e não o verde, e a lista verde vivia
    /// dentro de um `matches!` que nenhum teste conseguia enumerar. Por isso
    /// [`READ_ONLY_COMMANDS`] e [`GIT_READ_ONLY_SUBCOMMANDS`] são constantes —
    /// nome novo em qualquer uma das três listas entra na varredura sozinho.
    fn green_commands() -> Vec<String> {
        let mut out: Vec<String> = READ_ONLY_COMMANDS
            .iter()
            .chain(TRIVIAL_COMMANDS.iter())
            .map(|name| format!("{name} seed"))
            .collect();
        out.extend(
            GIT_READ_ONLY_SUBCOMMANDS
                .iter()
                .map(|sub| format!("git {sub} seed")),
        );
        out
    }

    /// A varredura do alfabeto aplicada ao VERDE — o mesmo eixo, o vizinho que
    /// faltava.
    ///
    /// Verde é auto-permitido sem prompt (ver [`green_allowed`]), então um
    /// comando verde com operador de shell é a MESMA classe de erro que um
    /// passe com cano: o primeiro token responde por si, e a linha faz outra
    /// coisa. Aqui o alfabeto é [`SHELL_METACHARACTERS`] e não
    /// [`OUTPUT_ROUTING`], porque sequenciar já basta — `cat x; rm -rf ~` é um
    /// dos quatro casos do relato.
    #[test]
    fn matriz_do_verde_nao_sobrevive_ao_alfabeto_de_operadores() {
        let mut checked = 0usize;
        for sep in SHELL_METACHARACTERS.iter().copied() {
            for placement in ROUTING_PLACEMENTS {
                for base in green_commands() {
                    let cmd = place(placement, &base, sep);
                    // `\n` e `\r` são operadores de shell E espaço em branco, e
                    // `classify_risk` começa por `trim()`. Na posição de
                    // moldura (`{sep}{cmd}{sep}`) os dois viram só padding:
                    // `"\nls seed\n"` volta a ser `ls seed`, um comando
                    // read-only sozinho, e verde ali está certo. O corte é por
                    // igualdade exata com a base — se sobrou qualquer coisa
                    // além do espaço, a linha entra na varredura.
                    if cmd.trim() == base {
                        continue;
                    }
                    checked += 1;
                    assert_ne!(
                        classify_risk(&cmd),
                        RiskLevel::Green,
                        "verde auto-permitido com operador de shell: {cmd:?}"
                    );
                }
            }
        }
        // Sensor do corte acima: se ele passar a engolir a varredura inteira, o
        // teste vira decoração sem ninguém notar.
        let total = SHELL_METACHARACTERS.len() * ROUTING_PLACEMENTS.len() * green_commands().len();
        assert!(
            checked * 10 > total * 9,
            "o corte do padding engoliu a varredura: {checked} de {total}"
        );
    }

    /// O sensor da varredura de cima: sem ele, "nunca devolver verde" passaria.
    ///
    /// Verde existe para o comando read-only sozinho não custar um prompt a
    /// cada leitura. A mesma linha que morre composta tem de sobreviver limpa,
    /// e a base é literalmente a mesma [`green_commands`].
    /// O que o portão custa, escrito para não ser redescoberto como surpresa.
    ///
    /// [`green_allowed`] olha CARACTERE, não sintaxe, então não distingue o
    /// `|` que canaliza do `|` que é alternância dentro das aspas de um regex.
    /// Medido sobre um corpus de 30 linhas read-only realistas, 6 caem de verde
    /// para amarelo, e são todas desta forma: metacaractere de regex ou de
    /// glob no argumento de um leitor.
    ///
    /// O custo é limitado a UM prompt: amarelo continua entrando no "sempre
    /// permitir" da sessão, ao contrário de vermelho. É o mesmo preço que
    /// [`TRIVIAL_COMMANDS`] já pagava desde antes (`echo "a|b"` nunca foi
    /// verde), e o lado certo de errar — um prompt a mais custa um clique, um
    /// verde a mais executa `cat payload.sh | zsh` sem perguntar.
    ///
    /// Distinguir aspas foi considerado e recusado: exigiria um parser de
    /// citação de shell, que é precisão que este módulo não sustenta — o mesmo
    /// argumento de [`OUTPUT_ROUTING`], no arquivo que já vazou por excesso de
    /// precisão.
    #[test]
    fn o_portao_do_verde_custa_amarelo_e_nunca_vermelho() {
        for cmd in [
            "grep -E 'a|b' file",
            r"grep '\bword\b' file",
            r#"grep "(foo)" x"#,
            "grep '$HOME' file",
            "wc -l < file",
            "cat a{1,2}.txt",
        ] {
            assert_eq!(
                classify_risk(cmd),
                RiskLevel::Yellow,
                "custo do portão passou de amarelo: {cmd:?}"
            );
        }
    }

    /// O outro lado da medida: a leitura do dia a dia continua verde, e sem
    /// prompt. Se esta lista encolher, o portão ficou largo demais.
    #[test]
    fn leitura_comum_continua_verde_sem_prompt() {
        for cmd in [
            "ls -la src",
            "cat package.json",
            "cat src/main.rs src/lib.rs",
            "head -n 20 README.md",
            "tail -f log.txt",
            "wc -l src/main.rs",
            "which node",
            "file target/debug/tyba",
            "pwd",
            "grep -r TODO src",
            r#"grep -rn "fn main" src"#,
            "git status",
            "git status --porcelain",
            "git log --oneline -5",
            "git log --format=%h",
            "git diff HEAD~1",
            "git diff --stat",
            "git show HEAD:src/lib.rs",
            "ls src/**/*.ts",
        ] {
            assert_eq!(
                classify_risk(cmd),
                RiskLevel::Green,
                "leitura comum deixou de ser verde: {cmd:?}"
            );
        }
    }

    #[test]
    fn matriz_do_verde_limpo_continua_verde() {
        let bases = green_commands();
        assert!(!bases.is_empty(), "sem base verde, o sensor não discrimina");
        for base in bases {
            assert_eq!(
                classify_risk(&base),
                RiskLevel::Green,
                "verde limpo deixou de ser verde: {base:?}"
            );
        }
    }

    /// O outro lado do alfabeto: sequenciar não é canalizar.
    ///
    /// Sem este sensor, "desligar todo passe sempre" passaria na varredura de
    /// cima — e desligar todo passe é recusar `echo git push main`, que é a
    /// recusa sem contorno que [`TEXT_ONLY_COMMANDS`] existe para evitar. O
    /// complemento é calculado a partir das duas constantes de produção, então
    /// mover um caractere de uma lista para a outra troca os dois lados juntos.
    #[test]
    fn matriz_do_passe_sobrevive_ao_alfabeto_que_so_sequencia() {
        let sequencers = sequencing_separators();
        assert!(
            !sequencers.is_empty(),
            "sem separador que só sequencia, o sensor não discrimina nada"
        );
        for sep in sequencers {
            for placement in ROUTING_PLACEMENTS {
                for name in TEXT_ONLY_COMMANDS {
                    for target in TRUNK_TARGETS {
                        let cmd = place(placement, &text_pass_command(name, target), sep);
                        assert!(
                            !is_refused_by_core(&cmd),
                            "recusa cega: sequenciar não leva a saída para lugar nenhum: {cmd:?}"
                        );
                    }
                }
            }
        }
    }

    /// A coluna de composição cruzada com a matriz inteira do push.
    ///
    /// A versão legível da varredura de cima: construções reais de shell, cada
    /// uma cruzada com as formas de escrever o push. Um `assert!` avulso pega a
    /// linha que o autor lembrou; cruzar faz um estreitamento derrubar milhares
    /// de casos de uma vez.
    #[test]
    fn matriz_de_push_para_trunk_composta_e_sempre_recusada() {
        for template in COMPOSITIONS {
            for push in push_commands_from(&[""], TRUNK_TARGETS) {
                let cmd = compose(template, &push);
                assert!(
                    is_refused_by_core(&cmd),
                    "push composto não recusado pelo core: {cmd:?}"
                );
                assert_eq!(
                    classify_risk(&cmd),
                    RiskLevel::Red,
                    "push composto não é vermelho: {cmd:?}"
                );
            }
        }
    }

    /// O preço medido do portão, item a item.
    ///
    /// Fixado de propósito: é uma lista de linhas que ANTES não eram recusadas
    /// e agora são. Quem um dia quiser um passe mais fino tem aqui o custo
    /// exato que estaria comprando de volta, e qualquer estreitamento futuro do
    /// portão faz este teste falhar em vez de passar em silêncio.
    #[test]
    fn falsos_positivos_novos_do_portao_estao_medidos() {
        // Busca legítima que passa por um cano ou por uma variável.
        assert!(is_refused_by_core(
            "grep -rn 'git push origin main' . | head -20"
        ));
        assert!(is_refused_by_core(
            "grep -r 'git push origin main' \"$DOCS\""
        ));
        assert!(is_refused_by_core(
            "grep -c 'git push origin main' docs/*.md > /tmp/contagem"
        ));
        // Subshell, que não canaliza nada — cai junto porque `(` é do alfabeto.
        assert!(is_refused_by_core("(echo git push origin main)"));
        // Mensagem de commit que cita a regra, numa linha com redirecionamento.
        assert!(is_refused_by_core(
            r#"git commit -m "git push origin main" > /dev/null"#
        ));
        // O contorno de todos é tirar a composição: a mesma linha, limpa,
        // continua passando.
        assert!(!is_refused_by_core("grep -rn 'git push origin main' ."));
        assert!(!is_refused_by_core("grep -r 'git push origin main' docs"));
        assert!(!is_refused_by_core("echo git push origin main"));
        assert!(!is_refused_by_core(
            r#"git commit -m "git push origin main""#
        ));
    }

    /// Verde é auto-aprovável: roda sem prompt nenhum quando o usuário liga a
    /// aprovação automática. Então a exigência não é "read-only no uso comum",
    /// é "read-only por argumento NENHUM" — o mesmo critério que já deixa
    /// `date`/`hostname` fora de [`TRIVIAL_COMMANDS`].
    #[test]
    fn binario_que_executa_argumento_nao_e_verde() {
        assert_ne!(classify_risk("rg --pre ./x pattern ."), RiskLevel::Green);
        assert_ne!(
            classify_risk("rg --hostname-bin ./x pattern ."),
            RiskLevel::Green
        );
        // Sem exceção por flag: o nome sai da lista inteiro, porque
        // `RIPGREP_CONFIG_PATH=./cfg rg pattern` traz `--pre` de um arquivo que
        // a linha de comando não mostra.
        assert_ne!(classify_risk("rg pattern src"), RiskLevel::Green);
        assert_ne!(classify_risk("ag --pager ./x pattern"), RiskLevel::Green);
        // Quem cumpre o critério continua verde — o contorno do `rg` é de uma
        // palavra.
        assert_eq!(classify_risk("grep -r TODO src"), RiskLevel::Green);
    }

    /// Preço medido de tirar `rg` do passe de texto: buscar a string passa a
    /// ser recusado. É o falso positivo que este módulo aceita de propósito, e
    /// é o único da família que tem contorno de uma palavra.
    #[test]
    fn busca_com_rg_que_cita_push_de_trunk_passa_a_ser_recusada() {
        assert!(is_refused_by_core("rg 'git push origin main' docs"));
        assert!(!is_refused_by_core("grep -r 'git push origin main' docs"));
    }

    /// Mensagem de commit é CONTEÚDO, não comando.
    ///
    /// `git commit -m "git push origin main"` tokeniza para
    /// `[git, commit, -m, "git, push, origin, main"]`, casa na posição 3 e caía
    /// na recusa hard-coded — um "não" incondicional e não-allowlistável, num
    /// `commit`. O `grep` recusado se reescreve trocando o programa; a mensagem
    /// de commit não tem para onde ir, e num repositório que DOCUMENTA a regra
    /// (este) a frase é o assunto do commit.
    #[test]
    fn mensagem_de_commit_que_cita_push_de_trunk_nao_e_recusada() {
        assert!(!is_refused_by_core(
            r#"git commit -m "git push origin main""#
        ));
        assert!(!is_refused_by_core(
            r#"git commit -am "explica por que git push origin master é recusado""#
        ));
        assert!(!is_refused_by_core(
            r#"git commit --message "git push origin main""#
        ));
        assert!(!is_refused_by_core(
            r#"git tag -m "git push origin main" v1"#
        ));
        assert!(!is_refused_by_core(
            r#"git merge --no-ff -m "git push origin main" feat/x"#
        ));
        assert!(!is_refused_by_core(
            r#"git -C /repo commit -m "git push origin main""#
        ));
        assert!(!is_refused_by_core(
            r#"git stash push -m "git push origin main""#
        ));
        assert!(!is_refused_by_core(
            r#"git notes add -m "git push origin main""#
        ));
        // Amarelo, não vermelho: é um commit, e amarelo é o default do commit.
        assert_eq!(
            classify_risk(r#"git commit -m "git push origin main""#),
            RiskLevel::Yellow
        );
    }

    /// A exceção da mensagem não pode reabrir o caminho principal.
    ///
    /// Ela vale para o operando de `-m` de um `git` que carrega mensagem, e
    /// para mais nada: substituição de comando dentro da mensagem já sai como
    /// segmento próprio no corte por caractere, e o resto da linha continua
    /// varrido posição a posição.
    #[test]
    fn a_excecao_da_mensagem_nao_abre_o_push() {
        assert!(is_refused_by_core(
            r#"git commit -m "$(git push origin main)""#
        ));
        assert!(is_refused_by_core(
            r#"git commit -m "wip" && git push origin main"#
        ));
        assert!(is_refused_by_core(
            r#"git commit -m "wip"; git push origin main"#
        ));
        assert!(is_refused_by_core(
            r#"git commit -m "wip" `git push origin main`"#
        ));
        // Mensagem que fecha em UM token não estica sobre o que vem depois.
        assert!(is_refused_by_core(
            r#"git commit -m 'wip' git push origin main"#
        ));
        // O `-m` de fora de um git que carrega mensagem não cega nada.
        assert!(is_refused_by_core("ssh host -m hmac git push origin main"));
        assert!(is_refused_by_core(
            "docker run -m 512m img git push origin main"
        ));
        // `-m` de subcomando cujo operando NÃO é mensagem (número de mainline)
        // continua varrido: omissão falha FECHADA.
        assert!(is_refused_by_core(
            r#"git cherry-pick -m git push origin main"#
        ));
        // Aspa que não fecha não vira passe: sem fim de valor, não há salto.
        assert!(is_refused_by_core(r#"git commit -m "git push origin main"#));
        // A mensagem some, o push aparece.
        assert!(is_refused_by_core("git commit -m wip git push origin main"));
    }

    #[test]
    fn mencao_a_push_em_comando_de_texto_nao_e_recusada() {
        for cmd in TEXT_ONLY_MENTIONS {
            assert!(
                !is_refused_by_core(cmd),
                "texto que menciona push virou recusa: {cmd:?}"
            );
        }
    }

    /// Invariante entre as duas perguntas que este módulo responde.
    ///
    /// Recusa e classificação usam a mesma varredura, e podem divergir de novo
    /// se alguém estreitar uma só. Divergência na direção perigosa é a mesma
    /// linha sendo negada por um caminho e liberada em BLOCO pelo outro:
    /// amarelo entra na allowlist de "sempre permitir" da sessão.
    ///
    /// O QUARTO conserto alargou o corpus para a composição, e por um motivo
    /// concreto: `echo git push origin main | zsh` saía AMARELO enquanto
    /// `… | sh` saía vermelho, porque `classify_risk` casa `| sh` como
    /// substring e nunca ouviu falar de `zsh`. A divergência não era teórica —
    /// era a mesma linha recusada por um caminho e allowlistável pelo outro,
    /// dependendo do nome do shell.
    #[test]
    fn recusado_pelo_core_nunca_e_allowlistavel() {
        let mut corpus = push_commands(TRUNK_TARGETS);
        corpus.extend(push_commands(NON_TRUNK_TARGETS));
        corpus.extend(TEXT_ONLY_MENTIONS.iter().map(|c| (*c).to_string()));
        for template in COMPOSITIONS {
            corpus.extend(
                push_commands_from(&[""], TRUNK_TARGETS)
                    .iter()
                    .map(|push| compose(template, push)),
            );
        }
        for sep in OUTPUT_ROUTING.iter().copied() {
            for placement in ROUTING_PLACEMENTS {
                for name in TEXT_ONLY_COMMANDS {
                    for target in TRUNK_TARGETS {
                        corpus.push(place(placement, &text_pass_command(name, target), sep));
                    }
                }
            }
        }
        for cmd in corpus {
            if is_refused_by_core(&cmd) {
                assert_eq!(
                    classify_risk(&cmd),
                    RiskLevel::Red,
                    "recusado pelo core mas não vermelho: {cmd:?}"
                );
            }
        }
    }

    #[test]
    fn verde_read_only() {
        assert_eq!(classify_risk("ls -la"), RiskLevel::Green);
        assert_eq!(classify_risk("git status"), RiskLevel::Green);
        assert_eq!(classify_risk("git log --oneline -5"), RiskLevel::Green);
        assert_eq!(classify_risk("git diff HEAD~1"), RiskLevel::Green);
        assert_eq!(classify_risk("grep -r TODO src"), RiskLevel::Green);
    }

    /// Os quatro casos do relato, na letra. Verde é AUTO-PERMITIDO —
    /// `agent/session.rs` mapeia `RiskLevel::Green` para
    /// `HookAction::Allow { reason: None }` —, então uma linha composta que
    /// saia verde executa sem prompt nenhum. O primeiro token é read-only; o
    /// resto da linha não é.
    ///
    /// Nenhum dos quatro casa checagem vermelha: `cmd.contains("| sh")` e
    /// `"| bash"` são substrings literais e não conhecem `zsh`, `python`,
    /// `node` nem `perl`; `first == "rm"` olha o PRIMEIRO token, e em
    /// `cat x; rm -rf ~` o primeiro token é `cat`.
    #[test]
    fn verde_read_only_nao_sobrevive_a_operador_de_shell() {
        assert_ne!(classify_risk("cat payload.sh | zsh"), RiskLevel::Green);
        assert_ne!(classify_risk("ls > /etc/algo"), RiskLevel::Green);
        assert_ne!(classify_risk("grep -h . seed | python"), RiskLevel::Green);
        assert_ne!(classify_risk("cat x; rm -rf ~"), RiskLevel::Green);
    }

    /// O vizinho com o mesmo defeito: o ramo do `git` read-only também
    /// concedia verde olhando só os dois primeiros tokens.
    ///
    /// `git status; rm -rf ~` já saía amarelo ANTES do conserto, mas por
    /// acidente: `split_whitespace` entrega `status;` colado, e a comparação
    /// com `status` falha. Com o `;` separado por espaço o mesmo comando saía
    /// verde — por isso o caso está aqui nas duas formas.
    #[test]
    fn verde_do_git_nao_sobrevive_a_operador_de_shell() {
        assert_ne!(classify_risk("git log | zsh"), RiskLevel::Green);
        assert_ne!(classify_risk("git diff > /etc/algo"), RiskLevel::Green);
        assert_ne!(classify_risk("git show $(cat x)"), RiskLevel::Green);
        assert_ne!(classify_risk("git status ; rm -rf ~"), RiskLevel::Green);
        assert_ne!(classify_risk("git status; rm -rf ~"), RiskLevel::Green);
    }

    #[test]
    fn amarelo_e_o_default() {
        assert_eq!(classify_risk("bun add left-pad"), RiskLevel::Yellow);
        assert_eq!(classify_risk("git commit -m 'x'"), RiskLevel::Yellow);
        assert_eq!(classify_risk("cargo build"), RiskLevel::Yellow);
        assert_eq!(classify_risk(""), RiskLevel::Yellow);
    }

    #[test]
    fn verde_comandos_triviais_sozinhos() {
        assert_eq!(classify_risk("sleep 15"), RiskLevel::Green);
        assert_eq!(classify_risk("echo hello world"), RiskLevel::Green);
        assert_eq!(classify_risk("pwd"), RiskLevel::Green);
        assert_eq!(classify_risk("true"), RiskLevel::Green);
        assert_eq!(classify_risk("false"), RiskLevel::Green);
        assert_eq!(classify_risk("whoami"), RiskLevel::Green);
        assert_eq!(classify_risk("uname -a"), RiskLevel::Green);
        assert_eq!(classify_risk("id -u"), RiskLevel::Green);
    }

    #[test]
    fn trivial_com_operador_de_shell_nao_e_verde() {
        assert_ne!(classify_risk("sleep 15; rm x"), RiskLevel::Green);
        assert_ne!(classify_risk("sleep 1 && rm x"), RiskLevel::Green);
        assert_ne!(classify_risk("echo x > file"), RiskLevel::Green);
        assert_ne!(classify_risk("echo x | grep y"), RiskLevel::Green);
        assert_ne!(classify_risk("echo $(whoami)"), RiskLevel::Green);
        assert_ne!(classify_risk("echo `id`"), RiskLevel::Green);
        assert_ne!(classify_risk("echo a > b < c"), RiskLevel::Green);
    }

    #[test]
    fn comando_com_efeito_ou_desconhecido_nao_e_trivial() {
        assert_eq!(classify_risk("date -s 2020-01-01"), RiskLevel::Yellow);
        assert_eq!(classify_risk("hostname new-name"), RiskLevel::Yellow);
        assert_eq!(
            classify_risk("some-random-binary --flag"),
            RiskLevel::Yellow
        );
    }

    fn approval(decision: Decision) -> Resolution {
        Resolution {
            decision,
            feedback: None,
        }
    }

    fn pending_request(
        manager: &ApprovalsManager,
        session_id: SessionId,
        command: &str,
    ) -> (ApprovalRequest, mpsc::Receiver<Resolution>) {
        let (tx, rx) = mpsc::channel();
        let request = manager
            .request_inner(session_id, ask(command, RiskLevel::Yellow), Some(tx), None)
            .expect("request deve entrar");
        (request, rx)
    }

    /// O histórico grava o pedido entre `new_request` e `enqueue`; nessa
    /// janela o pedido ainda não pode ser resolvido, então o `resolve` nunca
    /// chega antes da entrada pendente existir.
    #[test]
    fn new_request_is_not_resolvable_until_enqueued() {
        let manager = ApprovalsManager::new();
        let request = manager
            .new_request(
                SessionId::new_v4(),
                ask("rm -rf build", RiskLevel::Red),
                None,
            )
            .unwrap();
        assert!(manager.list_pending().is_empty());
        assert!(manager
            .resolve_inner(request.id, approval(Decision::Approved))
            .is_err());
        manager.enqueue(&request, None);
        assert_eq!(manager.list_pending().len(), 1);
        assert!(manager
            .resolve_inner(request.id, approval(Decision::Approved))
            .is_ok());
    }

    fn ask(command: &str, risk: RiskLevel) -> ApprovalAsk {
        ApprovalAsk {
            command: command.to_string(),
            allowlist_key: command.to_string(),
            cwd: None,
            context: None,
            risk,
            risk_reason: None,
            refused_by_core: false,
        }
    }

    #[test]
    fn resolve_entrega_decisao_ao_waiter_e_devolve_o_pedido() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (request, rx) = pending_request(&manager, session, "cargo build");

        let resolved = manager
            .resolve_inner(request.id, approval(Decision::Approved))
            .expect("resolve deve achar o pedido");

        assert_eq!(resolved.command, "cargo build");
        assert_eq!(rx.recv().unwrap().decision, Decision::Approved);
        assert!(manager.list_pending().is_empty());
    }

    #[test]
    fn waiters_concorrentes_resolvem_fora_de_ordem() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (first, rx_first) = pending_request(&manager, session, "a");
        let (second, rx_second) = pending_request(&manager, session, "b");
        let (third, rx_third) = pending_request(&manager, session, "c");

        manager
            .resolve_inner(third.id, Resolution::denied())
            .unwrap();
        manager
            .resolve_inner(first.id, approval(Decision::Approved))
            .unwrap();
        manager
            .resolve_inner(second.id, Resolution::denied())
            .unwrap();

        assert_eq!(rx_first.recv().unwrap().decision, Decision::Approved);
        assert_eq!(rx_second.recv().unwrap().decision, Decision::Denied);
        assert_eq!(rx_third.recv().unwrap().decision, Decision::Denied);
    }

    #[test]
    fn expire_nega_so_os_pendentes_da_sessao() {
        let manager = ApprovalsManager::new();
        let dying = SessionId::new_v4();
        let alive = SessionId::new_v4();
        let (_dying_req, rx_dying) = pending_request(&manager, dying, "a");
        let (_alive_req, rx_alive) = pending_request(&manager, alive, "b");

        let expired = manager.expire_session_inner(dying);

        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].session_id, dying);
        assert_eq!(rx_dying.recv().unwrap().decision, Decision::Denied);
        assert!(rx_alive.try_recv().is_err());
        assert_eq!(manager.list_pending().len(), 1);
        assert_eq!(manager.list_pending()[0].session_id, alive);
    }

    #[test]
    fn sempre_permitir_memoriza_o_comando_exato_da_sessao() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (request, rx) = pending_request(&manager, session, "cargo test");

        manager
            .resolve_inner(request.id, approval(Decision::ApprovedAlways))
            .unwrap();

        assert_eq!(rx.recv().unwrap().decision, Decision::ApprovedAlways);
        assert!(manager.is_session_allowed(session, "cargo test"));
        assert!(!manager.is_session_allowed(session, "cargo test --release"));
        assert!(!manager.is_session_allowed(SessionId::new_v4(), "cargo test"));
    }

    #[test]
    fn sempre_permitir_nunca_memoriza_vermelho() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (tx, _rx) = mpsc::channel();
        let request = manager
            .request_inner(session, ask("rm -rf build", RiskLevel::Red), Some(tx), None)
            .unwrap();

        manager
            .resolve_inner(request.id, approval(Decision::ApprovedAlways))
            .unwrap();

        assert!(!manager.is_session_allowed(session, "rm -rf build"));
    }

    #[test]
    fn allowlist_morre_com_a_sessao() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (request, _rx) = pending_request(&manager, session, "cargo test");
        manager
            .resolve_inner(request.id, approval(Decision::ApprovedAlways))
            .unwrap();
        assert!(manager.is_session_allowed(session, "cargo test"));

        manager.expire_session_inner(session);

        assert!(!manager.is_session_allowed(session, "cargo test"));
    }

    #[test]
    fn negar_com_feedback_entrega_o_texto_ao_waiter() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (request, rx) = pending_request(&manager, session, "rm build");

        manager
            .resolve_inner(
                request.id,
                Resolution {
                    decision: Decision::Denied,
                    feedback: Some("nao apague o build, rode cargo check".into()),
                },
            )
            .unwrap();

        let resolution = rx.recv().unwrap();
        assert_eq!(resolution.decision, Decision::Denied);
        assert_eq!(
            resolution.feedback.as_deref(),
            Some("nao apague o build, rode cargo check")
        );
    }

    #[test]
    fn approved_always_conta_como_aprovacao() {
        assert!(Decision::ApprovedAlways.is_approval());
        assert!(Decision::Approved.is_approval());
        assert!(!Decision::Denied.is_approval());
    }

    #[test]
    fn resolve_de_id_inexistente_erra_sem_tocar_pendentes() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let (_req, _rx) = pending_request(&manager, session, "a");

        assert!(manager
            .resolve_inner(999, approval(Decision::Approved))
            .is_err());
        assert_eq!(manager.list_pending().len(), 1);
    }

    /// Contrato com o webview: chave estável + argumento opcional.
    #[test]
    fn motivo_vai_ao_webview_como_chave_e_argumento() {
        let json = |r: &RedReason| serde_json::to_value(r).unwrap();
        assert_eq!(json(&RedReason::Sudo), serde_json::json!({ "key": "sudo" }));
        assert_eq!(
            json(&RedReason::OutsideWorktree {
                path: "/etc/hosts".into()
            }),
            serde_json::json!({ "key": "outside_worktree", "arg": "/etc/hosts" })
        );
        let chaves: Vec<&str> = [
            RedReason::Sudo,
            RedReason::Network,
            RedReason::PipeToShell,
            RedReason::RecursiveForceRemove,
            RedReason::Permissions,
            RedReason::GitPush,
            RedReason::PrCreate,
            RedReason::ForgeWrite { action: "a".into() },
            RedReason::OutsideWorktree { path: "p".into() },
            RedReason::WebAccess,
            RedReason::ClaudeConfigWrite,
        ]
        .iter()
        .map(RedReason::key)
        .collect();
        assert_eq!(
            chaves,
            [
                "sudo",
                "network",
                "pipe_to_shell",
                "recursive_force_remove",
                "permissions",
                "git_push",
                "pr_create",
                "forge_write",
                "outside_worktree",
                "web_access",
                "claude_config_write",
            ]
        );
    }

    #[test]
    fn pedido_serializa_o_motivo_e_nao_a_chave_da_allowlist() {
        let manager = ApprovalsManager::new();
        let mut red = ask("sudo ls", RiskLevel::Red);
        red.risk_reason = Some(RedReason::Sudo);
        let request = manager
            .request_inner(SessionId::new_v4(), red, None, None)
            .unwrap();
        let v = serde_json::to_value(&request).unwrap();
        assert_eq!(v["risk_reason"], serde_json::json!({ "key": "sudo" }));
        assert!(v.get("allowlist_key").is_none());

        let (yellow, _rx) = pending_request(&manager, SessionId::new_v4(), "cargo test");
        let v = serde_json::to_value(&yellow).unwrap();
        assert_eq!(v["risk_reason"], serde_json::Value::Null);
    }

    /// A recusa decidida sobre o texto inteiro vale mesmo que o texto exibido
    /// não mostre o push (cortado depois de 64 KiB).
    #[test]
    fn recusa_decidida_pelo_texto_inteiro_nao_vira_pedido() {
        let manager = ApprovalsManager::new();
        let mut cortado = ask("echo aaaa…[+30 bytes]", RiskLevel::Red);
        cortado.refused_by_core = true;
        assert!(manager
            .request_inner(SessionId::new_v4(), cortado, None, None)
            .is_err());
        assert!(manager.list_pending().is_empty());
    }

    #[test]
    fn pedido_de_comando_cru_recusa_push_escondido_depois_do_corte() {
        let command = format!("echo {} ; git push origin main", "a".repeat(70 * 1024));
        let ask = ApprovalAsk::for_command(command, None, None);
        assert!(ask.refused_by_core);
        assert!(ask.command.len() < 70 * 1024);
        assert_eq!(ask.allowlist_key.chars().count(), 500);
        assert!(ApprovalsManager::new()
            .request_inner(SessionId::new_v4(), ask, None, None)
            .is_err());
    }

    /// "Sempre permitir" memoriza a CHAVE (500 caracteres, como antes), não o
    /// texto exibido, que agora vai inteiro.
    #[test]
    fn sempre_permitir_memoriza_a_chave_e_nao_o_texto_exibido() {
        let manager = ApprovalsManager::new();
        let session = SessionId::new_v4();
        let long = "x".repeat(800);
        let mut pedido = ask(&long, RiskLevel::Yellow);
        pedido.allowlist_key = tool_action::allowlist_key(&long);
        let (tx, _rx) = mpsc::channel();
        let request = manager
            .request_inner(session, pedido, Some(tx), None)
            .unwrap();
        assert_eq!(request.command, long);
        manager
            .resolve_inner(request.id, approval(Decision::ApprovedAlways))
            .unwrap();
        assert!(manager.is_session_allowed(session, &"x".repeat(500)));
        assert!(!manager.is_session_allowed(session, &long));
    }
}
