# tyba-tailnet

Binário auxiliar em Go do Tailscale embutido (bloco T1). É só o cano: entra no tailnet com o `tsnet`, escuta uma porta, disca e diz quem é o par (WhoIs). Não decide nada. Autorização, pareamento, Noise e o portão ficam no core em Rust (T3–T5). Ainda não tem chamador: o T2 liga, atrás da flag `[experimental] tailnet`.

## O que nunca faz

- Não lê auth key, client secret nem ID token. Se houver **qualquer** `TS_*`/`TSNET_*` no env (`TS_AUTHKEY`, `TS_AUTH_KEY`, `TS_CLIENT_SECRET`, `TS_CLIENT_ID`, `TS_ID_TOKEN`, `TS_AUDIENCE`, `TS_CONTROL_URL`, `TSNET_FORCE_LOGIN` ou um knob do `envknob`), ele **recusa subir** (`ts_env`, código 6): os knobs são lidos na inicialização dos pacotes e não somem com `Unsetenv`. O T2 sobe o binário com env vazio, mais só o que for preciso (nada `TS_*`). O login é sempre pela URL.
- Não sobe servidor nem upload que o `tsnet` liga sozinho: eles saem do build pelas tags `ts_omit_*` (lista abaixo) e o binário **recusa subir** se algum ficou (`built_without_ts_omit_<nome>`, código 5). Isso inclui o logtail (`log.tailscale.com`) e o servidor HTTP peerapi, que no macOS escuta em **todas** as interfaces (spike: `TCP *:<porta> LISTEN`, alcançável por quem está no mesmo Wi-Fi). Além disso chama `envknob.SetNoLogsNoSupport()`. `Logf`/`UserLogf` são vazios. Nada vai para stdout. No stderr sai só uma palavra fixa quando ele recusa subir.
- Não usa `RunWebClient`, Funnel, `serve`, `ListenTLS`, SOCKS, `Loopback`, rota anunciada nem tag. O nó é persistente.
- Não escuta em TCP local nem em socket com caminho. Escuta no tailnet só a porta que o core pedir, uma vez.
- Não disca para fora do tailnet: `dial` só aceita IP em `100.64.0.0/10` ou `fd7a:115c:a1e0::/48`, nome curto (um rótulo) ou `<rótulo>.<sufixo MagicDNS do tailnet>` (`not_tailnet`). E mesmo assim o endereço é resolvido antes e tem de ser IP de um par roteado pelo Tailscale: o `Dial` do `tsnet` cai na rede do host para IP que não é par ou nome que o MagicDNS não conhece. Nome desconhecido ainda pode virar consulta ao DNS do host antes da recusa (vazamento do nome, não conexão).
- Não decide quem entra: toda conexão chega ao core com o WhoIs. O par com tag, o compartilhado e o de outro usuário também chegam. Quem recusa é o core.

## Build: o que sai por tag e o que fica

O build leva sempre estas tags (a mesma lista do CI, `TAILNET_TAGS` em `.github/workflows/gates.yml`, e do `omitted` em `main.go`):

```
TAILNET_TAGS=ts_omit_logtail,ts_omit_peerapiserver,ts_omit_debug,ts_omit_c2n,ts_omit_netlog,ts_omit_serve,ts_omit_webclient,ts_omit_ssh,ts_omit_taildrop,ts_omit_drive,ts_omit_relayserver,ts_omit_portlist,ts_omit_capture
```

Fora (o uso aqui é só `Listen` de uma porta, `Dial`, `WhoIs`, `Status`, login e logout):

| Tag | Por quê |
|---|---|
| `logtail` | Upload de log para `log.tailscale.com` (spike T0: calar `Logf` não para). |
| `peerapiserver` | Servidor HTTP do peerapi; no macOS escuta em todas as interfaces. Sem ele, `initPeerAPIListenerLocked` volta cedo. Taildrop, Taildrive, DoH de exit node e wake-on-LAN usam o peerapi, e nenhum serve aqui. |
| `debug` | Handlers de debug no c2n (pprof, netmap, prefs, goroutines) e no peerapi. |
| `c2n` | Handlers HTTP que o coordenador chama no nó. Sem `debug` sobraria o `/echo` (sonda de subnet router em HA), que não serve aqui. Não mexe em conexão. |
| `netlog` | Log de fluxos enviado para fora quando o tailnet liga. |
| `serve`, `webclient` | Serve/Funnel e o cliente web: nunca usados. |
| `ssh`, `taildrop`, `drive`, `relayserver` | Servidores que o `tsnet` não linka hoje (dependem de import ou de pref). A tag fecha a porta se uma versão nova passar a linkar. |
| `portlist` | Manda ao coordenador a lista de portas abertas do host. |
| `capture` | Captura de pacotes pela LocalAPI. |

Fica, de propósito:

- **`portmapper`** (UPnP, NAT-PMP, PCP): é cliente, pede ao roteador um mapeamento de porta UDP para o WireGuard. Sem ele a conexão direta atrás de NAT fica mais rara e mais tráfego vai por DERP. Mantido; **anotado para o T8** decidir se o mapeamento automático no roteador é aceitável no padrão.
- O socket UDP do WireGuard/disco (`magicsock`) escuta em todas as interfaces: é como a conexão direta funciona, e só fala WireGuard (sem chave, nada passa). Também para o T8 olhar com o resto da rede.
- `tailnetlock` (sem ele um tailnet com lock quebra), `dns` (MagicDNS dos nomes no `dial`), `netstack` (o nó inteiro roda nele), `useproxy` (proxy HTTP do sistema para chegar ao coordenador), `nattraversal`.
- `oauthkey` e `acme` vêm linkados pelo `tsnet` e ficam inertes: o primeiro só age com `AuthKey` (nunca setada; env `TS_*` recusado), o segundo só com `ListenTLS`/cert (nunca chamado).

## Como sobe

```
tyba-tailnet -state /caminho/absoluto/da/pasta-do-no
```

Ordem das checagens: build (5), env (6), argumentos (2), canal de controle (4), pasta (3).

- A pasta é do core. Ela tem de ser caminho absoluto e limpo (sem `..` nem `/` no fim), pasta de verdade (não symlink), modo `0700` e do próprio uid. Fora disso sai com código 3. O `umask` é `077`, e o `tsnet` grava ali só o `tailscaled.state` (0600).
- O **stdin tem de ser uma ponta de um `socketpair(AF_UNIX, SOCK_STREAM)`** criado pelo core. Terminal, pipe ou arquivo são recusados (código 4), então rodar à mão não faz nada.
- Códigos de saída: 0 (fim normal: o core fechou o canal, com EOF ou `ECONNRESET`, ou `logout`), 1 (erro fatal de protocolo), 2 (uso), 3 (pasta), 4 (canal de controle), 5 (build com alguma feature que devia sair por tag), 6 (`TS_*`/`TSNET_*` no env). Depois do `hello` só sai 0 ou 1; outro código (o runtime do Go sai com 2 num panic) o core trata como queda (`exited:<código>`), não como uso.

## Transporte: por que socketpair herdado com SCM_RIGHTS

O estudo deixava duas saídas: socket Unix com peercred na pasta privada, ou controle por stdin/stdout com os fluxos num socket Unix privado. Aqui vai uma terceira, mais fechada que as duas. O controle corre no socketpair que o core passa como stdin. Cada conexão do tailnet (aceita ou discada) vira um socketpair novo, e uma das pontas vai para o core **como descritor**, por `SCM_RIGHTS`, no mesmo quadro que descreve a conexão. O auxiliar copia bytes entre a conexão do `tsnet` e a outra ponta.

Assim não existe listener local de nenhum tipo, nem caminho no disco, nem token. Só o processo que criou o par fala com o auxiliar, e isso vale pela construção, não por uma checagem de peercred que pode falhar. Quando o core morre, o canal dá EOF e o auxiliar fecha o nó e sai. No lado Rust (T2), receber o descritor é `recvmsg` com `libc`, que o app já usa.

## Protocolo (versão 1)

Quadro: 4 bytes de tamanho big-endian, depois JSON, no máximo **16 KiB**. Tamanho 0, JSON inválido, campo desconhecido, chave repetida, chave com caixa diferente (`"OP"`, `"Proto"`: o `encoding/json` casaria sem caixa), sobra depois do objeto ou `id` 0 dão `bad_frame`. Acima do máximo dá `frame_too_large`. Erro fatal manda a resposta (com `id` 0 se o pedido não deu para ler) e fecha o canal.

O contrato fica amarrado nos dois lados por `testdata/proto_v1_golden.json`, com um exemplo de cada resposta e evento: o teste do Go (`golden_test.go`) prova que o servidor produz exatamente aqueles quadros e que todo campo dos tipos aparece lá; o do Rust (`proto.rs`), que o cliente aceita cada um. Campo novo num lado só quebra o teste.

Pedidos do core, sempre com `id` ≥ 1:

| `op` | Campos | Resposta `ok` |
|---|---|---|
| `hello` | `proto: 1` | `proto`. Tem de ser o primeiro quadro (senão `need_hello`, fatal). Versão diferente dá `unsupported_version` com o `proto` que o auxiliar fala (fatal). |
| `up` | `hostname` (um rótulo DNS em minúsculas, até 63), `control_url` opcional (`https`, sem usuário, query nem fragmento) | Sobe o nó. Uma vez só (`already_up`). |
| `status` | | `status: {state, self?: {login, user_id, stable_node_id, dns_name, ips, key_expiry}}`. `state` é o `BackendState` do Tailscale (`NeedsLogin`, `Starting`, `Running`…). `key_expiry` é RFC 3339 ou `null` (chave sem expiração); quando passa, o estado volta a `NeedsLogin`. |
| `login-url` | | `url`: a URL **crua**, como o coordenador mandou, ou vazia. **Texto não confiável**: o core confere `https` e o host do coordenador antes de mostrar (T2). Depois de `Running` → `NeedsLogin` (chave expirou) ela fica vazia até um `login`. |
| `login` | | Só em `NeedsLogin` (senão `not_needs_login`): pede ao coordenador um login interativo novo; a URL aparece depois em `login-url`. |
| `listen` | `port` (1–65535) | Uma porta, uma vez (`already_listening`). Cada conexão aceita gera um evento `incoming`. |
| `dial` | `host` (nome ou IP do tailnet, ver "O que nunca faz"), `port` | `peer` e `fd: true`, com o descritor anexado. Assíncrono: outras respostas podem chegar antes. Fora de `Running` responde `not_running` na hora, sem ocupar vaga. |
| `logout` | | `Logout` no coordenador. Depois o auxiliar fecha tudo e sai. Apagar a pasta é do core. |

Evento sem pedido: `{"event":"incoming","peer":{…},"fd":true}`, com o descritor anexado. Conexão cujo WhoIs falha é fechada sem evento.

`peer`: `login`, `user_id`, `stable_node_id`, `node_name`, `tags` (lista, vazia quando não tem), `shared` (nó compartilhado de outro tailnet) e `addr`. É informação, não decisão.

**Texto não confiável**, como a URL: `login`, `node_name`, `tags`, `stable_node_id` do `peer` e `login`, `dns_name` do `self` vêm do coordenador ou do par. O core passa cada um por `clean_label` antes de mostrar ou gravar. O auxiliar só limita o tamanho, para o quadro sempre caber: cada texto até 256 bytes depois de codificado em JSON (corte em fronteira de UTF-8), no máximo 32 tags.

Resposta que mesmo assim não caberia em 16 KiB (ex.: URL de login enorme) vira `{"id":<o mesmo>,"ok":false,"error":"response_too_large"}`; o canal segue.

Erros não fatais: `unknown_op`, `bad_args`, `not_up`, `already_up`, `already_listening`, `too_many_conns` (teto de 64 conexões vivas), `up_failed`, `status_failed`, `listen_failed`, `dial_failed`, `whois_failed`, `logout_failed`, `not_running`, `not_tailnet`, `not_needs_login`, `login_failed`, `response_too_large`, `internal`. Só códigos, sem texto livre.

### Contrato do descritor (para o T2)

- Quadro com `fd: true` leva exatamente um descritor no `SCM_RIGHTS` do seu primeiro byte. O core lê com `recvmsg` sempre e casa os descritores, em ordem, com os quadros marcados.
- **`MSG_CTRUNC`** no `recvmsg`, descritor sem quadro `fd: true`, ou quadro `fd: true` sem descritor pendente é **fatal**: o core mata o auxiliar (o casamento quadro↔fd não dá mais para confiar). Com `MSG_CTRUNC` o core lê o controle só até o `msg_controllen` devolvido (no macOS o `cmsg_len` continua dizendo o tamanho original) e fecha só os descritores inteiros ali dentro; os que o macOS instalou e não couberam não são recuperáveis (o número deles se perdeu) e vazam no core; o fatal mata o auxiliar, então não chega mais nenhum.
- **CLOEXEC** no descritor recebido: `MSG_CMSG_CLOEXEC` no Linux; no macOS (sem a flag) `fcntl(F_SETFD, FD_CLOEXEC)` logo depois do `recvmsg`. A ponta do core do socketpair de controle também é CLOEXEC, e a ponta do filho é fechada no core logo depois do spawn (senão o EOF nunca chega quando o core morre).
- O core lê o canal **o tempo todo**, com um leitor dedicado, e não só quando espera resposta: eventos `incoming` chegam sem pedido. No macOS o buffer de um socket Unix é de 8 KiB; parar de ler trava as escritas do auxiliar.
- **Fechar é fechar.** Não existe half-close: quando o core fecha (ou faz `shutdown`) a sua ponta, o auxiliar fecha a conexão do tailnet inteira e a vaga volta. O mesmo vale quando o par do tailnet fecha. Para encerrar uma direção e continuar lendo a outra, o protocolo de cima (T3) resolve.

## Build e testes

Go `1.27.5`, fixado pela linha `go` do `go.mod` (o `tailscale.com v1.106.5` exige no mínimo 1.27.4; o 1.27.5 traz correções de segurança em `net/http`, `encoding/json` e `mime`). Uma diretiva `toolchain go1.27.5` igual seria redundante, e o Go a recusa ("updates to go.mod needed"). O release e o job `tailnet` do CI instalam esse Go do tarball oficial conferido contra o sha256 fixado em `go-toolchain.sha256` (`scripts/install-go.sh`) e rodam com `GOTOOLCHAIN=local`. Subir o Go é mudar o `go.mod` e o `go-toolchain.sha256` no mesmo PR (as linhas saem de `https://go.dev/dl/?mode=json`).

O build que vai no app é o de `scripts/build-tailnet.sh` (a única definição das flags): `CGO_ENABLED=0`, `-trimpath`, `-buildvcs=false`, `-ldflags="-s -w -buildid="`, `-mod=readonly`, `go mod verify` antes, e recusa Go diferente do `go.mod`. É **reprodutível**: de outra pasta e com cache vazio sai byte a byte igual (o CI confere para linux e darwin, amd64 e arm64). O release compila, assina no macOS, calcula o sha256 e compila esse hash no app (`TYBA_TAILNET_SHA256`, `scripts/sidecars.sh`); o app só executa o binário da pasta do próprio executável cujo hash bate.

```
go vet ./...
go test -race -tags "$TAILNET_TAGS" ./...
GOOS=darwin GOARCH=arm64 ../../scripts/build-tailnet.sh tyba-tailnet
./tyba-tailnet -state /x </dev/null   # sai com 4: passou do build e do env, parou no stdin
```

Tamanho com as tags (`-s -w`, sem cgo): darwin/arm64 19,2 MB, darwin/amd64 20,6 MB, linux/amd64 20,8 MB, linux/arm64 19,3 MB.

### TYBA Dev com o tailnet

O app só executa o `tyba-tailnet` e o `tyba-ptyd` local cujo sha256 está compilado nele; build sem os hashes recusa (`no_hash`, e o portão dá `SPAWN_REFUSED`). Para o Dev, da raiz do repo (macOS Apple Silicon; no Intel troque o triplo por `x86_64-apple-darwin`; no Linux, `x86_64-unknown-linux-gnu`, que pede `rustup target add x86_64-unknown-linux-musl`):

```
scripts/sidecars.sh aarch64-apple-darwin                 # compila os dois, grava hashes e o --config
set -a; . src-tauri/sidecars/sidecars.env; set +a        # TYBA_TAILNET_SHA256 e TYBA_LOCAL_PTYD_SHA256 para o cargo
bunx tauri build --bundles app \
  --config src-tauri/tauri.dev.conf.json \
  --config src-tauri/tauri.sidecars.conf.json
```

As variáveis têm de estar no env do **mesmo** shell do `tauri build` (o `build.rs` recompila quando mudam). Confira antes de instalar: `Contents/MacOS/` do `TYBA Dev.app` leva `tyba-tailnet` e `tyba-ptyd-local` (o `tyba-ptyd` local; o nome não pode ser o de um pacote do workspace) com os hashes de `src-tauri/sidecars/sidecars.sha256`, e `grep -c -a <hash> "…/Contents/MacOS/tyba"` dá 1 para cada um. Rodar o `sidecars.sh` de novo muda o `tyba-ptyd` (build novo) e pede rebuild do app.

Os testes não usam rede nem login: o nó é um falso atrás da interface `node`. O teste de integração com tailnet de verdade só roda à mão (`live_test.go`, tags `tailnet_live` mais `$TAILNET_TAGS`).
