//go:build tailnet_live && (darwin || linux)

// Integration test against a real tailnet. Never runs in CI: it needs a
// browser login. Run by hand:
//
//	mkdir -m 700 /some/private/dir
//	TYBA_TAILNET_LIVE_DIR=/some/private/dir \
//	  go test -tags "tailnet_live,$TAILNET_TAGS" -run Live -v -timeout 10m
//
// with TAILNET_TAGS as in README.md.
//
// The node keys stay in that dir: keep it outside the repo and delete it after.

package main

import (
	"context"
	"crypto/rand"
	"encoding/hex"
	"net"
	"os"
	"strings"
	"testing"
	"time"

	"tailscale.com/envknob"
)

func TestLiveListenDialWhoIs(t *testing.T) {
	if in := builtWith(); len(in) > 0 {
		t.Fatalf("build with the ts_omit_* tags of README.md; still in: %v", in)
	}
	dir := os.Getenv("TYBA_TAILNET_LIVE_DIR")
	if dir == "" {
		t.Skip("TYBA_TAILNET_LIVE_DIR not set")
	}
	if tsEnv(os.Environ()) {
		t.Fatal("unset every TS_*/TSNET_* variable")
	}
	envknob.SetNoLogsNoSupport()
	if err := checkStateDir(dir); err != nil {
		t.Fatal(err)
	}

	core, aux := unixPair()
	defer core.Close()
	s := newServer(aux, dir, newTSNode)
	cl := &client{t: t, c: core, done: make(chan error, 1)}
	go func() { cl.done <- s.run(context.Background()) }()

	cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion})
	rnd := make([]byte, 3)
	rand.Read(rnd)
	if m := cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-" + hex.EncodeToString(rnd)}); m["ok"] != true {
		t.Fatalf("up: %v", m)
	}

	var self map[string]any
	shown := ""
	deadline := time.Now().Add(5 * time.Minute)
	for time.Now().Before(deadline) {
		st := cl.call(map[string]any{"id": 3, "op": "status"})["status"].(map[string]any)
		if st["state"] == "Running" {
			self = st["self"].(map[string]any)
			break
		}
		if u, _ := cl.call(map[string]any{"id": 4, "op": "login-url"})["url"].(string); u != "" && u != shown {
			shown = u
			t.Logf("open to log in (untrusted text, check the host): %s", u)
		}
		time.Sleep(time.Second)
	}
	if self == nil {
		t.Fatal("node never reached Running")
	}

	if m := cl.call(map[string]any{"id": 5, "op": "listen", "port": 7651}); m["ok"] != true {
		t.Fatalf("listen: %v", m)
	}
	host := strings.TrimSuffix(self["dns_name"].(string), ".")
	cl.send(map[string]any{"id": 6, "op": "dial", "host": host, "port": 7651})

	// Two frames, in any order: the dial response and the incoming event.
	got := map[string]map[string]any{}
	conns := map[string]net.Conn{}
	for len(got) < 2 {
		m, err := cl.recv()
		if err != nil {
			t.Fatal(err)
		}
		key := "dial"
		if m["event"] == "incoming" {
			key = "incoming"
		}
		got[key] = m
		conns[key] = cl.popFD()
	}
	if got["dial"]["ok"] != true {
		t.Fatalf("dial: %v", got["dial"])
	}
	in := got["incoming"]["peer"].(map[string]any)
	if in["user_id"] != self["user_id"] || in["shared"] != false {
		t.Fatalf("incoming peer %v, self %v", in, self)
	}
	t.Logf("incoming peer: node=%v tags=%v", in["stable_node_id"], in["tags"])
	defer conns["dial"].Close()
	defer conns["incoming"].Close()
	echo(t, conns["dial"], conns["incoming"], "ping")
	echo(t, conns["incoming"], conns["dial"], "pong")
}
