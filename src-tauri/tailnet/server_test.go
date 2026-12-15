//go:build darwin || linux

package main

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net"
	"os"
	"strings"
	"sync"
	"syscall"
	"testing"
	"time"
)

// --- fake node: no network, no login ---

type fakeListener struct {
	conns  chan net.Conn
	closed chan struct{}
}

func (l *fakeListener) Accept() (net.Conn, error) {
	select {
	case c := <-l.conns:
		return c, nil
	case <-l.closed:
		return nil, net.ErrClosed
	}
}
func (l *fakeListener) Close() error   { close(l.closed); return nil }
func (l *fakeListener) Addr() net.Addr { return &net.UnixAddr{Name: "fake", Net: "unix"} }

type fakeNode struct {
	ln       *fakeListener
	dialed   chan net.Conn // tailnet side of each dial, for the test
	whoisErr error
	peer     *Peer // WhoIs answer when set
	self     *Self // Status.Self when set
	closed   chan struct{}

	mu      sync.Mutex
	state   string
	authURL string
}

func newFakeNode() *fakeNode {
	return &fakeNode{
		ln:     &fakeListener{conns: make(chan net.Conn, 4), closed: make(chan struct{})},
		dialed: make(chan net.Conn, 4),
		closed: make(chan struct{}),
		state:  "Running",
	}
}

func (n *fakeNode) set(state, authURL string) {
	n.mu.Lock()
	n.state, n.authURL = state, authURL
	n.mu.Unlock()
}

func (n *fakeNode) Status(context.Context) (*Status, error) {
	n.mu.Lock()
	defer n.mu.Unlock()
	return &Status{State: n.state, authURL: n.authURL, magicDNSSuffix: "tail-fake.ts.net", Self: n.self}, nil
}

// StartLogin is what the coordinator does: a fresh URL, still NeedsLogin.
func (n *fakeNode) StartLogin(context.Context) error {
	n.set("NeedsLogin", "https://login.example/a/new")
	return nil
}
func (n *fakeNode) Listen(int) (net.Listener, error) { return n.ln, nil }
func (n *fakeNode) Dial(_ context.Context, host string, _ int) (net.Conn, error) {
	if host == "unreachable" {
		return nil, errors.New("no route")
	}
	a, b := unixPair()
	n.dialed <- b
	return a, nil
}
func (n *fakeNode) WhoIs(_ context.Context, addr string) (*Peer, error) {
	if n.whoisErr != nil {
		return nil, n.whoisErr
	}
	if n.peer != nil {
		p := *n.peer
		p.Tags = append([]string{}, n.peer.Tags...)
		return &p, nil
	}
	return &Peer{Login: "owner@example.com", UserID: 7, StableNodeID: "nFAKE", NodeName: "peer",
		Tags: []string{}, Addr: addr}, nil
}
func (n *fakeNode) Logout(context.Context) error { return nil }
func (n *fakeNode) Close() error                 { close(n.closed); return nil }

// --- test client: what the core does in Rust ---

type client struct {
	t    *testing.T
	c    *net.UnixConn
	buf  []byte
	fds  []int
	done chan error
}

func unixPair() (*net.UnixConn, *net.UnixConn) {
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err != nil {
		panic(err)
	}
	conv := func(fd int) *net.UnixConn {
		f := os.NewFile(uintptr(fd), "pair")
		c, err := net.FileConn(f)
		f.Close()
		if err != nil {
			panic(err)
		}
		return c.(*net.UnixConn)
	}
	return conv(fds[0]), conv(fds[1])
}

func start(t *testing.T, fn *fakeNode) *client {
	t.Helper()
	core, aux := unixPair()
	s := newServer(aux, "/unused", func(string, string, string) (node, error) { return fn, nil })
	cl := &client{t: t, c: core, done: make(chan error, 1)}
	go func() { cl.done <- s.run(context.Background()) }()
	t.Cleanup(func() { core.Close() })
	return cl
}

func startHello(t *testing.T, fn *fakeNode) *client {
	cl := start(t, fn)
	if r := cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion}); r["ok"] != true {
		t.Fatalf("hello: %v", r)
	}
	return cl
}

func (cl *client) sendRaw(b []byte) {
	cl.t.Helper()
	if _, err := cl.c.Write(b); err != nil {
		cl.t.Fatal(err)
	}
}

func (cl *client) send(v any) {
	cl.t.Helper()
	b, err := json.Marshal(v)
	if err != nil {
		cl.t.Fatal(err)
	}
	hdr := make([]byte, 4)
	binary.BigEndian.PutUint32(hdr, uint32(len(b)))
	cl.sendRaw(append(hdr, b...))
}

// recv reads one frame and any fds that came with it (recvmsg + SCM_RIGHTS).
func (cl *client) recv() (map[string]any, error) {
	cl.c.SetReadDeadline(time.Now().Add(35 * time.Second))
	for {
		if len(cl.buf) >= 4 {
			n := int(binary.BigEndian.Uint32(cl.buf))
			if len(cl.buf) >= 4+n {
				var m map[string]any
				if err := json.Unmarshal(cl.buf[4:4+n], &m); err != nil {
					return nil, err
				}
				cl.buf = cl.buf[4+n:]
				return m, nil
			}
		}
		b := make([]byte, 4096)
		oob := make([]byte, syscall.CmsgSpace(4*4))
		n, oobn, _, _, err := cl.c.ReadMsgUnix(b, oob)
		if oobn > 0 {
			msgs, perr := syscall.ParseSocketControlMessage(oob[:oobn])
			if perr != nil {
				return nil, perr
			}
			for _, m := range msgs {
				fds, perr := syscall.ParseUnixRights(&m)
				if perr != nil {
					return nil, perr
				}
				cl.fds = append(cl.fds, fds...)
			}
		}
		cl.buf = append(cl.buf, b[:n]...)
		if err != nil {
			return nil, err
		}
	}
}

func (cl *client) call(v any) map[string]any {
	cl.t.Helper()
	cl.send(v)
	m, err := cl.recv()
	if err != nil {
		cl.t.Fatalf("recv: %v", err)
	}
	return m
}

func (cl *client) popFD() *net.UnixConn {
	cl.t.Helper()
	if len(cl.fds) != 1 {
		cl.t.Fatalf("want exactly 1 fd, got %d", len(cl.fds))
	}
	f := os.NewFile(uintptr(cl.fds[0]), "recv")
	cl.fds = nil
	c, err := net.FileConn(f)
	f.Close()
	if err != nil {
		cl.t.Fatal(err)
	}
	return c.(*net.UnixConn)
}

// expectClosed: after a fatal error the aux closes the channel and run ends.
func (cl *client) expectClosed() {
	cl.t.Helper()
	if _, err := cl.recv(); !errors.Is(err, io.EOF) {
		cl.t.Fatalf("want EOF after fatal error, got %v", err)
	}
	select {
	case <-cl.done:
	case <-time.After(5 * time.Second):
		cl.t.Fatal("server did not stop")
	}
}

func wantErr(t *testing.T, m map[string]any, code string) {
	t.Helper()
	if m["ok"] != false || m["error"] != code {
		t.Fatalf("want error %q, got %v", code, m)
	}
}

func echo(t *testing.T, a, b net.Conn, msg string) {
	t.Helper()
	if _, err := a.Write([]byte(msg)); err != nil {
		t.Fatal(err)
	}
	b.SetReadDeadline(time.Now().Add(5 * time.Second))
	got := make([]byte, len(msg))
	if _, err := io.ReadFull(b, got); err != nil || string(got) != msg {
		t.Fatalf("got %q, %v", got, err)
	}
}

// --- tests ---

func TestHelloMustComeFirst(t *testing.T) {
	cl := start(t, newFakeNode())
	wantErr(t, cl.call(map[string]any{"id": 1, "op": "status"}), errNeedHello)
	cl.expectClosed()
}

func TestWrongVersionIsFatal(t *testing.T) {
	cl := start(t, newFakeNode())
	m := cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion + 1})
	wantErr(t, m, errUnsupportedVersion)
	if m["proto"] != float64(protoVersion) {
		t.Fatalf("error must say the version it speaks: %v", m)
	}
	cl.expectClosed()
}

func TestOversizeFrameIsFatal(t *testing.T) {
	cl := start(t, newFakeNode())
	hdr := make([]byte, 4)
	binary.BigEndian.PutUint32(hdr, maxFrame+1)
	cl.sendRaw(hdr)
	m, err := cl.recv()
	if err != nil {
		t.Fatal(err)
	}
	wantErr(t, m, errFrameTooLarge)
	cl.expectClosed()
}

func TestMalformedJSONIsFatal(t *testing.T) {
	for name, body := range map[string]string{
		"not json":      "{nope",
		"unknown field": `{"id":1,"op":"hello","proto":1,"authkey":"x"}`,
		"trailing":      `{"id":1,"op":"hello","proto":1}{}`,
		"id zero":       `{"id":0,"op":"hello","proto":1}`,
		"duplicate key": `{"id":1,"op":"hello","proto":1,"proto":1}`,
		"other case":    `{"id":1,"op":"hello","Proto":1}`,
		"case dup":      `{"id":1,"op":"hello","proto":1,"OP":"up"}`,
		"not object":    `[1]`,
	} {
		t.Run(name, func(t *testing.T) {
			cl := start(t, newFakeNode())
			hdr := make([]byte, 4)
			binary.BigEndian.PutUint32(hdr, uint32(len(body)))
			cl.sendRaw(append(hdr, body...))
			m, err := cl.recv()
			if err != nil {
				t.Fatal(err)
			}
			wantErr(t, m, errBadFrame)
			cl.expectClosed()
		})
	}
}

func TestUnknownOpKeepsChannel(t *testing.T) {
	cl := startHello(t, newFakeNode())
	for _, op := range []string{"serve", "funnel", "loopback", "authkey", ""} {
		wantErr(t, cl.call(map[string]any{"id": 2, "op": op}), errUnknownOp)
	}
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "hello", "proto": 1}), errBadArgs)
	wantErr(t, cl.call(map[string]any{"id": 4, "op": "status"}), errNotUp)
}

func TestNeedsUp(t *testing.T) {
	cl := startHello(t, newFakeNode())
	for _, op := range []string{"status", "login-url", "login", "listen", "dial", "logout"} {
		wantErr(t, cl.call(map[string]any{"id": 2, "op": op, "port": 1, "host": "x"}), errNotUp)
	}
}

func TestUpValidatesArgs(t *testing.T) {
	cl := startHello(t, newFakeNode())
	for _, a := range []map[string]any{
		{"hostname": ""},
		{"hostname": "Tyba-Host"},
		{"hostname": "-tyba"},
		{"hostname": "tyba.local"},
		{"hostname": "tyba", "control_url": "http://hs.example"},
		{"hostname": "tyba", "control_url": "https://user:pw@hs.example"},
		{"hostname": "tyba", "control_url": "https://hs.example/?x=1"},
		{"hostname": "tyba", "control_url": "file:///etc/passwd"},
	} {
		a["id"], a["op"] = 2, "up"
		wantErr(t, cl.call(a), errBadArgs)
	}
	ok := cl.call(map[string]any{"id": 3, "op": "up", "hostname": "tyba-a1b2", "control_url": "https://hs.example"})
	if ok["ok"] != true {
		t.Fatalf("up: %v", ok)
	}
	wantErr(t, cl.call(map[string]any{"id": 4, "op": "up", "hostname": "tyba-a1b2"}), errAlreadyUp)
}

func TestStatusAndLoginURL(t *testing.T) {
	fn := newFakeNode()
	fn.set("NeedsLogin", "https://login.example/a/abc")
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	st := cl.call(map[string]any{"id": 3, "op": "status"})
	if st["ok"] != true || st["status"].(map[string]any)["state"] != "NeedsLogin" {
		t.Fatalf("status: %v", st)
	}
	if _, leaked := st["url"]; leaked {
		t.Fatal("status must not carry the login URL")
	}
	u := cl.call(map[string]any{"id": 4, "op": "login-url"})
	if u["url"] != "https://login.example/a/abc" {
		t.Fatalf("login-url: %v", u)
	}
}

func TestListenOnceAndIncomingCarriesWhoIsAndFD(t *testing.T) {
	fn := newFakeNode()
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "listen", "port": 0}), errBadArgs)
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "listen", "port": 70000}), errBadArgs)
	if m := cl.call(map[string]any{"id": 4, "op": "listen", "port": 7651}); m["ok"] != true {
		t.Fatalf("listen: %v", m)
	}
	wantErr(t, cl.call(map[string]any{"id": 5, "op": "listen", "port": 7652}), errAlreadyListening)

	tailnetSide, auxSide := unixPair()
	defer tailnetSide.Close()
	fn.ln.conns <- auxSide

	ev, err := cl.recv()
	if err != nil {
		t.Fatal(err)
	}
	if ev["event"] != "incoming" || ev["fd"] != true {
		t.Fatalf("event: %v", ev)
	}
	peer := ev["peer"].(map[string]any)
	if peer["login"] != "owner@example.com" || peer["stable_node_id"] != "nFAKE" ||
		peer["shared"] != false || peer["tags"] == nil {
		t.Fatalf("peer: %v", peer)
	}
	core := cl.popFD()
	defer core.Close()
	echo(t, tailnetSide, core, "from the tailnet")
	echo(t, core, tailnetSide, "from the core")

	// No half-close: the core shutting its write side ends the connection.
	core.CloseWrite()
	tailnetSide.SetReadDeadline(time.Now().Add(5 * time.Second))
	if n, err := tailnetSide.Read(make([]byte, 1)); n != 0 || !errors.Is(err, io.EOF) {
		t.Fatalf("want EOF, got %d %v", n, err)
	}
}

func TestIncomingWithoutWhoIsIsDropped(t *testing.T) {
	fn := newFakeNode()
	fn.whoisErr = errors.New("unknown peer")
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	cl.call(map[string]any{"id": 3, "op": "listen", "port": 7651})

	tailnetSide, auxSide := unixPair()
	defer tailnetSide.Close()
	fn.ln.conns <- auxSide
	tailnetSide.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := tailnetSide.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("connection without WhoIs must be closed, got %v", err)
	}
	// No event came before this response, and no fd.
	m := cl.call(map[string]any{"id": 4, "op": "status"})
	if m["id"] != float64(4) || len(cl.fds) != 0 {
		t.Fatalf("unexpected frame or fd: %v fds=%d", m, len(cl.fds))
	}
}

func TestDialCarriesWhoIsAndFD(t *testing.T) {
	fn := newFakeNode()
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "dial", "host": "bad host", "port": 7651}), errBadArgs)
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "dial", "host": "peer", "port": 0}), errBadArgs)
	wantErr(t, cl.call(map[string]any{"id": 4, "op": "dial", "host": "unreachable", "port": 7651}), errDialFailed)

	m := cl.call(map[string]any{"id": 5, "op": "dial", "host": "tyba-peer", "port": 7651})
	if m["ok"] != true || m["fd"] != true || m["id"] != float64(5) {
		t.Fatalf("dial: %v", m)
	}
	if m["peer"].(map[string]any)["login"] != "owner@example.com" {
		t.Fatalf("dial peer: %v", m)
	}
	core := cl.popFD()
	defer core.Close()
	peerSide := <-fn.dialed
	defer peerSide.Close()
	echo(t, core, peerSide, "ping")
	echo(t, peerSide, core, "pong")
}

func TestTooManyConns(t *testing.T) {
	fn := newFakeNode()
	core, aux := unixPair()
	s := newServer(aux, "/unused", func(string, string, string) (node, error) { return fn, nil })
	s.maxConns = 1
	cl := &client{t: t, c: core, done: make(chan error, 1)}
	go func() { cl.done <- s.run(context.Background()) }()
	defer core.Close()
	cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion})
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	if m := cl.call(map[string]any{"id": 3, "op": "dial", "host": "a", "port": 1}); m["ok"] != true {
		t.Fatalf("dial: %v", m)
	}
	defer cl.popFD().Close()
	wantErr(t, cl.call(map[string]any{"id": 4, "op": "dial", "host": "b", "port": 1}), errTooManyConns)
}

func TestLogoutEndsProcessAndClosesNode(t *testing.T) {
	fn := newFakeNode()
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	if m := cl.call(map[string]any{"id": 3, "op": "logout"}); m["ok"] != true {
		t.Fatalf("logout: %v", m)
	}
	cl.expectClosed()
	select {
	case <-fn.closed:
	default:
		t.Fatal("node not closed")
	}
}

func TestCoreGoneClosesNode(t *testing.T) {
	fn := newFakeNode()
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	cl.c.Close()
	select {
	case err := <-cl.done:
		if err != nil {
			t.Fatalf("EOF must end cleanly: %v", err)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("server did not stop")
	}
	<-fn.closed
}

// Item of the T1 gate: the core closes its fd while the tailnet peer stays
// silent. The tailnet connection must close whole and give the slot back.
func TestCoreCloseFreesSlotWithSilentPeer(t *testing.T) {
	fn := newFakeNode()
	core, aux := unixPair()
	s := newServer(aux, "/unused", func(string, string, string) (node, error) { return fn, nil })
	s.maxConns = 1
	cl := &client{t: t, c: core, done: make(chan error, 1)}
	go func() { cl.done <- s.run(context.Background()) }()
	defer core.Close()
	cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion})
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	cl.call(map[string]any{"id": 3, "op": "listen", "port": 7651})

	silentPeer, auxSide := unixPair()
	defer silentPeer.Close()
	fn.ln.conns <- auxSide
	if ev, err := cl.recv(); err != nil || ev["event"] != "incoming" {
		t.Fatalf("event: %v %v", ev, err)
	}
	cl.popFD().Close() // the core is done; the peer never writes nor closes

	silentPeer.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := silentPeer.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("tailnet side must be closed, got %v", err)
	}
	// release runs right after the close; give it a moment.
	deadline := time.Now().Add(5 * time.Second)
	for id := 4; ; id++ {
		m := cl.call(map[string]any{"id": id, "op": "dial", "host": "tyba-peer", "port": 1})
		if m["ok"] == true {
			cl.popFD().Close()
			(<-fn.dialed).Close()
			break
		}
		if m["error"] != errTooManyConns || time.Now().After(deadline) {
			t.Fatalf("slot not released: %v", m)
		}
		time.Sleep(10 * time.Millisecond)
	}
}

func TestLoginAfterKeyExpiry(t *testing.T) {
	fn := newFakeNode()
	exp := time.Date(2027, 1, 2, 3, 4, 5, 0, time.UTC)
	fn.self = &Self{Login: "owner@example.com", StableNodeID: "nSELF", IPs: []string{}, KeyExpiry: &exp}
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})

	st := cl.call(map[string]any{"id": 3, "op": "status"})["status"].(map[string]any)
	if st["self"].(map[string]any)["key_expiry"] != "2027-01-02T03:04:05Z" {
		t.Fatalf("status must carry key_expiry: %v", st)
	}
	wantErr(t, cl.call(map[string]any{"id": 4, "op": "login"}), errNotNeedsLogin)

	// The key expired: NeedsLogin, and no URL until a login starts.
	fn.set("NeedsLogin", "")
	if u := cl.call(map[string]any{"id": 5, "op": "login-url"}); u["url"] != "" {
		t.Fatalf("login-url: %v", u)
	}
	if m := cl.call(map[string]any{"id": 6, "op": "login"}); m["ok"] != true {
		t.Fatalf("login: %v", m)
	}
	if u := cl.call(map[string]any{"id": 7, "op": "login-url"}); u["url"] != "https://login.example/a/new" {
		t.Fatalf("login-url after login: %v", u)
	}
}

func TestResponseTooLargeKeepsID(t *testing.T) {
	fn := newFakeNode()
	fn.set("NeedsLogin", "https://login.example/"+strings.Repeat("a", 17000))
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	m := cl.call(map[string]any{"id": 9, "op": "login-url"})
	wantErr(t, m, errResponseTooLarge)
	if m["id"] != float64(9) {
		t.Fatalf("id: %v", m)
	}
	// The channel stays open.
	if m := cl.call(map[string]any{"id": 10, "op": "status"}); m["ok"] != true {
		t.Fatalf("status: %v", m)
	}
}

func TestIncomingPeerIsClamped(t *testing.T) {
	fn := newFakeNode()
	big := strings.Repeat("\x01", 5000) // escapes to \u0001: 6 bytes each in JSON
	tags := make([]string, 200)
	for i := range tags {
		tags[i] = big
	}
	fn.peer = &Peer{Login: big, StableNodeID: big, NodeName: "é" + big, Tags: tags}
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	cl.call(map[string]any{"id": 3, "op": "listen", "port": 7651})
	tailnetSide, auxSide := unixPair()
	defer tailnetSide.Close()
	fn.ln.conns <- auxSide
	ev, err := cl.recv()
	if err != nil || ev["event"] != "incoming" {
		t.Fatalf("event: %v %v", ev, err)
	}
	defer cl.popFD().Close()
	p := ev["peer"].(map[string]any)
	if len(p["tags"].([]any)) != maxTags {
		t.Fatalf("tags not capped: %d", len(p["tags"].([]any)))
	}
	for _, v := range append([]any{p["login"], p["node_name"], p["stable_node_id"]}, p["tags"].([]any)...) {
		b, _ := json.Marshal(v)
		if len(b)-2 > maxTextField || len(b) < 40 {
			t.Fatalf("field not clamped to %d encoded bytes: %d", maxTextField, len(b)-2)
		}
	}
	if !strings.HasPrefix(p["node_name"].(string), "é") {
		t.Fatalf("node_name cut wrong: %q", p["node_name"])
	}
}

func TestDialOnlyInsideTailnet(t *testing.T) {
	fn := newFakeNode()
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	for _, h := range []string{"8.8.8.8", "192.168.1.10", "127.0.0.1", "::1", "fd00::1",
		"peer.example.com", "tyba-peer.other.ts.net", "a.b.tail-fake.ts.net", "fe80::1"} {
		wantErr(t, cl.call(map[string]any{"id": 3, "op": "dial", "host": h, "port": 1}), errNotTailnet)
	}
	for i, h := range []string{"tyba-peer", "tyba-peer.tail-fake.ts.net", "TYBA-peer.tail-fake.ts.net.",
		"100.64.0.1", "100.127.255.254", "fd7a:115c:a1e0::1"} {
		m := cl.call(map[string]any{"id": 10 + i, "op": "dial", "host": h, "port": 1})
		if m["ok"] != true {
			t.Fatalf("%s: %v", h, m)
		}
		cl.popFD().Close()
		(<-fn.dialed).Close()
	}
}

func TestDialBeforeRunningAnswersNow(t *testing.T) {
	fn := newFakeNode()
	fn.set("NeedsLogin", "")
	core, aux := unixPair()
	s := newServer(aux, "/unused", func(string, string, string) (node, error) { return fn, nil })
	s.maxConns = 1
	cl := &client{t: t, c: core, done: make(chan error, 1)}
	go func() { cl.done <- s.run(context.Background()) }()
	defer core.Close()
	cl.call(map[string]any{"id": 1, "op": "hello", "proto": protoVersion})
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	for id := 3; id < 6; id++ {
		wantErr(t, cl.call(map[string]any{"id": id, "op": "dial", "host": "tyba-peer", "port": 1}), errNotRunning)
	}
	if s.conns != 0 {
		t.Fatalf("not_running took a slot: %d", s.conns)
	}
}

func TestDialWhoIsFailed(t *testing.T) {
	fn := newFakeNode()
	fn.whoisErr = errors.New("unknown peer")
	cl := startHello(t, fn)
	cl.call(map[string]any{"id": 2, "op": "up", "hostname": "tyba-x"})
	wantErr(t, cl.call(map[string]any{"id": 3, "op": "dial", "host": "tyba-peer", "port": 1}), errWhoIsFailed)
	if len(cl.fds) != 0 {
		t.Fatal("whois_failed must not carry an fd")
	}
	peerSide := <-fn.dialed
	peerSide.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := peerSide.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Fatalf("dialed connection must be closed, got %v", err)
	}
}

func TestChannelResetIsNormalEnd(t *testing.T) {
	for _, err := range []error{io.EOF, syscall.ECONNRESET,
		&net.OpError{Op: "read", Err: os.NewSyscallError("read", syscall.ECONNRESET)}} {
		if !channelClosed(err) {
			t.Errorf("%v: not a normal end", err)
		}
	}
	if channelClosed(io.ErrUnexpectedEOF) || channelClosed(syscall.EBADF) {
		t.Error("truncated frame or other error taken as a normal end")
	}
}
