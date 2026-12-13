# tyba-tailnet

Binário auxiliar em Go do Tailscale embutido (bloco T1). É só o cano: entra no tailnet com o `tsnet`, escuta uma porta, disca e diz quem é o par (WhoIs). Não decide nada. Autorização, pareamento, Noise e o portão ficam no core em Rust (T3–T5). Ainda não tem chamador: o T2 liga, atrás da flag `[experimental] tailnet`.

## O que nunca faz

- Não lê auth key, client secret nem ID token. `TS_AUTHKEY`, `TS_AUTH_KEY`, `TS_CLIENT_SECRET`, `TS_CLIENT_ID`, `TS_ID_TOKEN`, `TS_AUDIENCE`, `TS_CONTROL_URL`, `TSNET_FORCE_LOGIN` e qualquer outro `TS_*`/`TSNET_*` saem do env no início. O login é sempre pela URL. Os knobs lidos na inicialização dos pacotes escapam disso, então o core sobe o binário com env vazio.
- Não manda log para `log.tailscale.com`: o build leva `-tags ts_omit_logtail` e o binário recusa subir sem ela (`built_without_ts_omit_logtail`). Além disso chama `envknob.SetNoLogsNoSupport()`. `Logf`/`UserLogf` são vazios. Nada vai para stdout. No stderr sai só uma palavra fixa quando ele recusa subir.
- Não usa `RunWebClient`, Funnel, `serve`, `ListenTLS`, SOCKS, `Loopback`, rota anunciada nem tag. O nó é persistente.
- Não escuta em TCP local nem em socket com caminho. Escuta no tailnet só a porta que o core pedir, uma vez.
- Não decide quem entra: toda conexão chega ao core com o WhoIs. O par com tag, o compartilhado e o de outro usuário também chegam. Quem recusa é o core.

## Como sobe

```
tyba-tailnet -state /caminho/absoluto/da/pasta-do-no
```

- A pasta é do core. Ela tem de ser caminho absoluto e limpo (sem `..` nem `/` no fim), pasta de verdade (não symlink), modo `0700` e do próprio uid. Fora disso sai com código 3. O `umask` é `077`, e o `tsnet` grava ali só o `tailscaled.state` (0600).
- O **stdin tem de ser uma ponta de um `socketpair(AF_UNIX, SOCK_STREAM)`** criado pelo core. Terminal, pipe ou arquivo são recusados (código 4), então rodar à mão não faz nada.
- Códigos de saída: 0 (fim normal: o core fechou o canal, ou `logout`), 1 (erro fatal de protocolo), 2 (uso, ou build sem `ts_omit_logtail`), 3 (pasta), 4 (canal de controle).

## Transporte: por que socketpair herdado com SCM_RIGHTS

O estudo deixava duas saídas: socket Unix com peercred na pasta privada, ou controle por stdin/stdout com os fluxos num socket Unix privado. Aqui vai uma terceira, mais fechada que as duas. O controle corre no socketpair que o core passa como stdin. Cada conexão do tailnet (aceita ou discada) vira um socketpair novo, e uma das pontas vai para o core **como descritor**, por `SCM_RIGHTS`, no mesmo quadro que descreve a conexão. O auxiliar copia bytes entre a conexão do `tsnet` e a outra ponta.

Assim não existe listener local de nenhum tipo, nem caminho no disco, nem token. Só o processo que criou o par fala com o auxiliar, e isso vale pela construção, não por uma checagem de peercred que pode falhar. Quando o core morre, o canal dá EOF e o auxiliar fecha o nó e sai. No lado Rust (T2), receber o descritor é `recvmsg` com `libc`, que o app já usa.

## Protocolo (versão 1)

Quadro: 4 bytes de tamanho big-endian, depois JSON, no máximo **16 KiB**. Tamanho 0, JSON inválido, campo desconhecido, sobra depois do objeto ou `id` 0 dão `bad_frame`. Acima do máximo dá `frame_too_large`. Erro fatal manda a resposta (com `id` 0 se o pedido não deu para ler) e fecha o canal.

Pedidos do core, sempre com `id` ≥ 1:

| `op` | Campos | Resposta `ok` |
|---|---|---|
| `hello` | `proto: 1` | `proto`. Tem de ser o primeiro quadro (senão `need_hello`, fatal). Versão diferente dá `unsupported_version` com o `proto` que o auxiliar fala (fatal). |
| `up` | `hostname` (um rótulo DNS em minúsculas, até 63), `control_url` opcional (`https`, sem usuário, query nem fragmento) | Sobe o nó. Uma vez só (`already_up`). |
| `status` | | `status: {state, self?: {login, user_id, stable_node_id, dns_name, ips}}`. `state` é o `BackendState` do Tailscale (`NeedsLogin`, `Starting`, `Running`…). |
| `login-url` | | `url`: a URL **crua**, como o coordenador mandou, ou vazia. **Texto não confiável**: o core confere `https` e o host do coordenador antes de mostrar (T2). |
| `listen` | `port` (1–65535) | Uma porta, uma vez (`already_listening`). Cada conexão aceita gera um evento `incoming`. |
| `dial` | `host` (nome ou IP do tailnet), `port` | `peer` e `fd: true`, com o descritor anexado. Assíncrono: outras respostas podem chegar antes. |
| `logout` | | `Logout` no coordenador. Depois o auxiliar fecha tudo e sai. Apagar a pasta é do core. |

Evento sem pedido: `{"event":"incoming","peer":{…},"fd":true}`, com o descritor anexado. Conexão cujo WhoIs falha é fechada sem evento.

`peer`: `login`, `user_id`, `stable_node_id`, `node_name`, `tags` (lista, vazia quando não tem), `shared` (nó compartilhado de outro tailnet) e `addr`. É informação, não decisão.

Quadro com `fd: true` leva exatamente um descritor no `SCM_RIGHTS` do seu primeiro byte. O core lê com `recvmsg` sempre e casa os descritores, em ordem, com os quadros marcados.

Erros não fatais: `unknown_op`, `bad_args`, `not_up`, `already_up`, `already_listening`, `too_many_conns` (teto de 64 conexões vivas), `up_failed`, `status_failed`, `listen_failed`, `dial_failed`, `whois_failed`, `logout_failed`, `internal`. Só códigos, sem texto livre.

## Build e testes

Go `1.27.4`, fixado pela linha `go` do `go.mod`: o `tailscale.com v1.106.5` exige essa versão. Uma diretiva `toolchain go1.27.4` igual seria redundante, e o Go a recusa ("updates to go.mod needed"). O CI usa a versão do `go.mod` com `GOTOOLCHAIN=local`.

```
go vet ./...
go test -race ./...
CGO_ENABLED=0 go build -trimpath -tags ts_omit_logtail -ldflags="-s -w" -o tyba-tailnet .
```

Os testes não usam rede nem login: o nó é um falso atrás da interface `node`. O teste de integração com tailnet de verdade só roda à mão (`live_test.go`, tags `tailnet_live ts_omit_logtail`).
