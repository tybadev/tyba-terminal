//go:build darwin || linux

package main

import (
	"bytes"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestReadFrame(t *testing.T) {
	frame, err := encodeFrame(map[string]int{"id": 1})
	if err != nil {
		t.Fatal(err)
	}
	b, err := readFrame(bytes.NewReader(frame))
	if err != nil || string(b) != `{"id":1}` {
		t.Fatalf("round trip: %q %v", b, err)
	}
	if _, err := readFrame(bytes.NewReader([]byte{0, 0, 0, 0})); err != protoError(errBadFrame) {
		t.Fatalf("zero length: %v", err)
	}
	if _, err := readFrame(bytes.NewReader([]byte{0, 0, 0x40, 1})); err != protoError(errFrameTooLarge) {
		t.Fatalf("too large: %v", err)
	}
	if _, err := readFrame(bytes.NewReader(frame[:len(frame)-1])); !errors.Is(err, io.ErrUnexpectedEOF) {
		t.Fatalf("truncated: %v", err)
	}
	if _, err := encodeFrame(strings.Repeat("x", maxFrame)); err != protoError(errFrameTooLarge) {
		t.Fatalf("encode too large: %v", err)
	}
}

func TestValidators(t *testing.T) {
	for _, s := range []string{"tyba-a1", "a", strings.Repeat("a", 63)} {
		if !validHostname(s) {
			t.Errorf("hostname %q refused", s)
		}
	}
	for _, s := range []string{"", "A", "a_b", "a.b", "-a", "a-", strings.Repeat("a", 64), "a b"} {
		if validHostname(s) {
			t.Errorf("hostname %q accepted", s)
		}
	}
	for _, s := range []string{"tyba-x", "tyba-x.tail1234.ts.net", "100.64.0.1", "fd7a:115c:a1e0::1"} {
		if !validDialHost(s) {
			t.Errorf("dial host %q refused", s)
		}
	}
	for _, s := range []string{"", "a/b", "a b", "a@b", "a\x00", strings.Repeat("a", 254)} {
		if validDialHost(s) {
			t.Errorf("dial host %q accepted", s)
		}
	}
}

func TestStateDir(t *testing.T) {
	base := t.TempDir()
	good := filepath.Join(base, "node")
	if err := os.Mkdir(good, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := checkStateDir(good); err != nil {
		t.Fatalf("0700 dir refused: %v", err)
	}

	open := filepath.Join(base, "open")
	os.Mkdir(open, 0o700)
	os.Chmod(open, 0o755)
	link := filepath.Join(base, "link")
	if err := os.Symlink(good, link); err != nil {
		t.Fatal(err)
	}
	file := filepath.Join(base, "file")
	os.WriteFile(file, nil, 0o700)

	for name, dir := range map[string]string{
		"mode 0755":     open,
		"symlink":       link,
		"symlink+slash": link + "/",
		"dotdot":        good + "/../node",
		"relative":      "node",
		"regular file":  file,
		"missing":       filepath.Join(base, "missing"),
		"empty":         "",
	} {
		if err := checkStateDir(dir); err == nil {
			t.Errorf("%s: accepted %q", name, dir)
		}
	}
}

func TestScrubEnvRemovesCredentials(t *testing.T) {
	keys := []string{"TS_AUTHKEY", "TS_AUTH_KEY", "TS_CLIENT_SECRET", "TS_CLIENT_ID",
		"TS_ID_TOKEN", "TS_AUDIENCE", "TS_CONTROL_URL", "TSNET_FORCE_LOGIN"}
	for _, k := range keys {
		t.Setenv(k, "synthetic-not-a-key")
	}
	t.Setenv("TYBA_KEEP", "1")
	scrubEnv()
	for _, k := range keys {
		if _, ok := os.LookupEnv(k); ok {
			t.Errorf("%s still set", k)
		}
	}
	if os.Getenv("TYBA_KEEP") != "1" {
		t.Error("scrub removed an unrelated var")
	}
}

func TestControlChannelMustBeStreamSocket(t *testing.T) {
	r, w, err := os.Pipe()
	if err != nil {
		t.Fatal(err)
	}
	defer w.Close()
	if _, err := controlConn(r); err == nil {
		t.Fatal("pipe accepted as control channel")
	}
	f, err := os.CreateTemp(t.TempDir(), "x")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := controlConn(f); err == nil {
		t.Fatal("file accepted as control channel")
	}
	a, b := unixPair()
	defer b.Close()
	af, err := a.File()
	a.Close()
	if err != nil {
		t.Fatal(err)
	}
	c, err := controlConn(af)
	if err != nil {
		t.Fatalf("socketpair refused: %v", err)
	}
	c.Close()
}
