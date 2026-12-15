//go:build darwin || linux

package main

import (
	"context"
	"errors"
	"io"
	"net"
	"os"
	"sync"
	"syscall"
	"time"
)

const (
	statusTimeout = 5 * time.Second
	whoisTimeout  = 5 * time.Second
	// A dial takes at most statusTimeout (the Running check before the
	// slot) + dialTimeout + whoisTimeout = 25 s here. The core waits longer
	// (DIAL_TIMEOUT, 30 s, src/tailnet/mod.rs), so the helper gives up first:
	// the core gets the reason (status_failed, dial_failed or whois_failed)
	// and the slot is released here, never an fd nobody waits for. A Rust
	// test reads these three lines and checks the 5 s margin.
	dialTimeout   = 15 * time.Second
	logoutTimeout = 15 * time.Second
	// defaultMaxConns caps live tailnet connections (incoming + dialed).
	// Past it, an incoming connection is closed before WhoIs.
	defaultMaxConns = 64
)

// node is the tailnet side. The real one is tsNode (tsnet); tests use a fake,
// so the protocol is tested without network and without login.
type node interface {
	Status(ctx context.Context) (*Status, error)
	Listen(port int) (net.Listener, error)
	Dial(ctx context.Context, host string, port int) (net.Conn, error)
	WhoIs(ctx context.Context, addr string) (*Peer, error)
	// StartLogin asks the coordination server for a new login URL.
	StartLogin(ctx context.Context) error
	Logout(ctx context.Context) error
	Close() error
}

// newNodeFunc starts a node in dir (already checked) with the given hostname.
type newNodeFunc func(dir, hostname, controlURL string) (node, error)

type server struct {
	ctl      *net.UnixConn
	dir      string
	newNode  newNodeFunc
	maxConns int

	wmu sync.Mutex // serializes writes on ctl

	// Touched only by the read loop.
	hello bool
	node  node
	ln    net.Listener

	cmu   sync.Mutex
	conns int
}

func newServer(ctl *net.UnixConn, dir string, nn newNodeFunc) *server {
	return &server{ctl: ctl, dir: dir, newNode: nn, maxConns: defaultMaxConns}
}

// run serves the control channel until EOF, logout or a fatal protocol error.
// On return the node is closed and every tailnet connection with it.
func (s *server) run(ctx context.Context) error {
	defer s.shutdown()
	for {
		b, err := readFrame(s.ctl)
		if err != nil {
			var pe protoError
			if errors.As(err, &pe) {
				s.reply(response{Error: string(pe)})
				return pe
			}
			if channelClosed(err) {
				return nil // the core closed its end (EOF or ECONNRESET)
			}
			return err
		}
		req, err := decodeRequest(b)
		if err != nil {
			s.reply(response{Error: errBadFrame})
			return err
		}
		if !s.hello {
			if req.Op != "hello" {
				s.reply(response{ID: req.ID, Error: errNeedHello})
				return protoError(errNeedHello)
			}
			if req.Proto != protoVersion {
				s.reply(response{ID: req.ID, Error: errUnsupportedVersion, Proto: protoVersion})
				return protoError(errUnsupportedVersion)
			}
			s.hello = true
			s.reply(response{ID: req.ID, OK: true, Proto: protoVersion})
			continue
		}
		if done := s.handle(ctx, req); done {
			return nil
		}
	}
}

// handle runs one request after hello. Returns true when the process must end.
func (s *server) handle(ctx context.Context, req request) bool {
	fail := func(code string) { s.reply(response{ID: req.ID, Error: code}) }
	switch req.Op {
	case "status", "login-url", "login", "listen", "dial", "logout":
		if s.node == nil {
			fail(errNotUp)
			return false
		}
	}
	switch req.Op {
	case "hello":
		fail(errBadArgs) // only once, as the first frame

	case "up":
		if s.node != nil {
			fail(errAlreadyUp)
			return false
		}
		if !validHostname(req.Hostname) || !validControlURL(req.ControlURL) {
			fail(errBadArgs)
			return false
		}
		n, err := s.newNode(s.dir, req.Hostname, req.ControlURL)
		if err != nil {
			fail(errUpFailed)
			return false
		}
		s.node = n
		s.reply(response{ID: req.ID, OK: true})

	case "status", "login-url":
		sctx, cancel := context.WithTimeout(ctx, statusTimeout)
		st, err := s.node.Status(sctx)
		cancel()
		if err != nil {
			fail(errStatusFailed)
			return false
		}
		if req.Op == "status" {
			if st.Self != nil {
				clampSelf(st.Self)
			}
			s.reply(response{ID: req.ID, OK: true, Status: st})
		} else {
			u := st.authURL
			s.reply(response{ID: req.ID, OK: true, URL: &u})
		}

	case "login":
		// Only from NeedsLogin: after the key expires (Running -> NeedsLogin)
		// login-url stays empty until a new interactive login starts.
		sctx, cancel := context.WithTimeout(ctx, statusTimeout)
		defer cancel()
		st, err := s.node.Status(sctx)
		if err != nil {
			fail(errStatusFailed)
			return false
		}
		if st.State != "NeedsLogin" {
			fail(errNotNeedsLogin)
			return false
		}
		if err := s.node.StartLogin(sctx); err != nil {
			fail(errLoginFailed)
			return false
		}
		s.reply(response{ID: req.ID, OK: true})

	case "listen":
		if s.ln != nil {
			fail(errAlreadyListening)
			return false
		}
		if !validPort(req.Port) {
			fail(errBadArgs)
			return false
		}
		ln, err := s.node.Listen(req.Port)
		if err != nil {
			fail(errListenFailed)
			return false
		}
		s.ln = ln
		s.reply(response{ID: req.ID, OK: true})
		go s.acceptLoop(ctx, ln, s.node)

	case "dial":
		if !validDialHost(req.Host) || !validPort(req.Port) {
			fail(errBadArgs)
			return false
		}
		// Before Running, tsnet's Dial would block until the deadline holding
		// a slot: answer now instead.
		sctx, cancel := context.WithTimeout(ctx, statusTimeout)
		st, err := s.node.Status(sctx)
		cancel()
		if err != nil {
			fail(errStatusFailed)
			return false
		}
		if st.State != "Running" {
			fail(errNotRunning)
			return false
		}
		if !tailnetHost(req.Host, st.magicDNSSuffix) {
			fail(errNotTailnet)
			return false
		}
		if !s.acquire() {
			fail(errTooManyConns)
			return false
		}
		go s.dial(ctx, req, s.node)

	case "logout":
		lctx, cancel := context.WithTimeout(ctx, logoutTimeout)
		err := s.node.Logout(lctx)
		cancel()
		if err != nil {
			fail(errLogoutFailed)
			return false
		}
		s.reply(response{ID: req.ID, OK: true})
		return true

	default:
		fail(errUnknownOp)
	}
	return false
}

func (s *server) acceptLoop(ctx context.Context, ln net.Listener, n node) {
	for {
		c, err := ln.Accept()
		if err != nil {
			return
		}
		if !s.acquire() {
			c.Close()
			continue
		}
		go func() {
			wctx, cancel := context.WithTimeout(ctx, whoisTimeout)
			peer, err := n.WhoIs(wctx, c.RemoteAddr().String())
			cancel()
			if err != nil {
				// Nobody to tell: no identity, no connection.
				c.Close()
				s.release()
				return
			}
			clampPeer(peer)
			// On failure handOff already closed c and released the slot.
			s.handOff(c, event{Event: "incoming", Peer: peer, FD: true})
		}()
	}
}

func (s *server) dial(ctx context.Context, req request, n node) {
	dctx, cancel := context.WithTimeout(ctx, dialTimeout)
	c, err := n.Dial(dctx, req.Host, req.Port)
	cancel()
	if err != nil {
		s.release()
		s.reply(response{ID: req.ID, Error: errDialFailed})
		return
	}
	wctx, cancel := context.WithTimeout(ctx, whoisTimeout)
	peer, err := n.WhoIs(wctx, c.RemoteAddr().String())
	cancel()
	if err != nil {
		c.Close()
		s.release()
		s.reply(response{ID: req.ID, Error: errWhoIsFailed})
		return
	}
	clampPeer(peer)
	if err := s.handOff(c, response{ID: req.ID, OK: true, Peer: peer, FD: true}); err != nil {
		if err == protoError(errFrameTooLarge) {
			s.reply(response{ID: req.ID, Error: errResponseTooLarge})
		} else {
			s.reply(response{ID: req.ID, Error: errInternal})
		}
	}
}

// handOff creates a private socketpair, sends one end to the core with msg
// (SCM_RIGHTS on the control channel) and copies bytes between the other end
// and the tailnet connection. The slot taken by acquire is released when the
// copy ends (either side ending ends it), or here on failure.
func (s *server) handOff(c net.Conn, msg any) error {
	local, remote, err := socketPair()
	if err != nil {
		c.Close()
		s.release()
		return err
	}
	err = s.sendWithFD(msg, remote)
	remote.Close()
	if err != nil {
		local.Close()
		c.Close()
		s.release()
		return err
	}
	go func() {
		pump(c, local)
		s.release()
	}()
	return nil
}

func (s *server) acquire() bool {
	s.cmu.Lock()
	defer s.cmu.Unlock()
	if s.conns >= s.maxConns {
		return false
	}
	s.conns++
	return true
}

func (s *server) release() {
	s.cmu.Lock()
	s.conns--
	s.cmu.Unlock()
}

// reply sends one response. One that does not fit in maxFrame (say, a huge
// login URL) becomes response_too_large for the same id, so the core is never
// left waiting.
func (s *server) reply(msg response) {
	b, err := encodeFrame(msg)
	if err != nil {
		b, err = encodeFrame(response{ID: msg.ID, Error: errResponseTooLarge})
		if err != nil {
			return
		}
	}
	s.wmu.Lock()
	defer s.wmu.Unlock()
	s.ctl.Write(b)
}

func (s *server) sendWithFD(msg any, f *os.File) error {
	b, err := encodeFrame(msg)
	if err != nil {
		return err
	}
	s.wmu.Lock()
	defer s.wmu.Unlock()
	n, _, err := s.ctl.WriteMsgUnix(b, syscall.UnixRights(int(f.Fd())), nil)
	if err != nil {
		return err
	}
	if n < len(b) {
		_, err = s.ctl.Write(b[n:])
	}
	return err
}

func (s *server) shutdown() {
	if s.ln != nil {
		s.ln.Close()
	}
	if s.node != nil {
		s.node.Close()
	}
	s.ctl.Close()
}

// channelClosed says the core is gone: EOF, or ECONNRESET when it closed with
// data still unread. Both are a normal end.
func channelClosed(err error) bool {
	return errors.Is(err, io.EOF) || errors.Is(err, syscall.ECONNRESET)
}

// socketPair returns an anonymous connected pair, close-on-exec: the local end
// as a net.Conn, the end for the core as a file to send over SCM_RIGHTS.
func socketPair() (net.Conn, *os.File, error) {
	syscall.ForkLock.RLock()
	fds, err := syscall.Socketpair(syscall.AF_UNIX, syscall.SOCK_STREAM, 0)
	if err == nil {
		syscall.CloseOnExec(fds[0])
		syscall.CloseOnExec(fds[1])
	}
	syscall.ForkLock.RUnlock()
	if err != nil {
		return nil, nil, err
	}
	lf := os.NewFile(uintptr(fds[0]), "tailnet-local")
	local, err := net.FileConn(lf) // dups the fd
	lf.Close()
	if err != nil {
		syscall.Close(fds[1])
		return nil, nil, err
	}
	return local, os.NewFile(uintptr(fds[1]), "tailnet-core"), nil
}

// pump copies both ways until either side ends (EOF or error), then closes
// both. No half-close: when the core closes its end, the tailnet connection
// is closed whole, so a silent peer cannot hold a slot.
func pump(a, b net.Conn) {
	var once sync.Once
	closeBoth := func() { once.Do(func() { a.Close(); b.Close() }) }
	done := make(chan struct{}, 2)
	cp := func(dst, src net.Conn) {
		io.Copy(dst, src)
		closeBoth()
		done <- struct{}{}
	}
	go cp(a, b)
	go cp(b, a)
	<-done
	<-done
	closeBoth()
}
