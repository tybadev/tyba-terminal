//go:build darwin || linux

// tyba-tailnet is the TYBA's tailnet pipe: it joins the tailnet with tsnet,
// listens on one port, dials, and says who the peer is (WhoIs). It decides
// nothing: every security decision belongs to the core. See README.md.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"os"
	"path/filepath"
	"strings"
	"syscall"

	"tailscale.com/envknob"
	"tailscale.com/feature/buildfeatures"
)

// Exit codes, with a fixed word on stderr. Nothing else is ever written.
const (
	exitOK       = 0
	exitProto    = 1
	exitUsage    = 2
	exitStateDir = 3
	exitControl  = 4
)

func main() { os.Exit(realMain(os.Args[1:])) }

func realMain(args []string) int {
	scrubEnv()
	syscall.Umask(0o077)

	// The logtail must be compiled out (-tags ts_omit_logtail): silencing
	// Logf/UserLogf does not stop the upload to log.tailscale.com (spike T0).
	if buildfeatures.HasLogTail {
		return die(exitUsage, "built_without_ts_omit_logtail")
	}
	// And the knob too, in case some path still reads it.
	envknob.SetNoLogsNoSupport()

	fs := flag.NewFlagSet("tyba-tailnet", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	state := fs.String("state", "", "")
	if err := fs.Parse(args); err != nil || fs.NArg() != 0 || *state == "" {
		return die(exitUsage, "usage")
	}
	if err := checkStateDir(*state); err != nil {
		return die(exitStateDir, "state_dir")
	}
	ctl, err := controlConn(os.Stdin)
	if err != nil {
		return die(exitControl, "control_channel")
	}
	if err := newServer(ctl, *state, newTSNode).run(context.Background()); err != nil {
		return exitProto
	}
	return exitOK
}

func die(code int, word string) int {
	fmt.Fprintln(os.Stderr, "tyba-tailnet:", word)
	return code
}

// scrubEnv removes every credential tsnet would read from the environment
// (TS_AUTHKEY, TS_AUTH_KEY, TS_CLIENT_SECRET, TS_CLIENT_ID, TS_ID_TOKEN,
// TS_AUDIENCE, TS_CONTROL_URL, TSNET_FORCE_LOGIN) and every other TS_*/TSNET_*
// knob. Package init already ran, so knobs read at init are not covered: the
// core spawns this binary with an empty environment.
func scrubEnv() {
	for _, kv := range os.Environ() {
		k, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(k, "TS_") || strings.HasPrefix(k, "TSNET_") {
			os.Unsetenv(k)
		}
	}
}

// checkStateDir accepts only an absolute, clean path to a real directory (not a
// symlink), mode 0700, owned by this uid. The core creates it; this is the
// last check before tsnet writes the node keys in it.
func checkStateDir(dir string) error {
	if !filepath.IsAbs(dir) || filepath.Clean(dir) != dir {
		return errors.New("state dir: not an absolute clean path")
	}
	fi, err := os.Lstat(dir)
	if err != nil {
		return err
	}
	if fi.Mode()&os.ModeSymlink != 0 {
		return errors.New("state dir: symlink")
	}
	if !fi.IsDir() {
		return errors.New("state dir: not a directory")
	}
	if fi.Mode().Perm() != 0o700 {
		return errors.New("state dir: mode is not 0700")
	}
	st, ok := fi.Sys().(*syscall.Stat_t)
	if !ok || st.Uid != uint32(os.Getuid()) {
		return errors.New("state dir: not owned by this user")
	}
	return nil
}

// controlConn turns stdin into the control channel. It must be one end of a
// stream socketpair made by the core: a terminal, a pipe or a file is refused,
// so the binary does nothing when run by hand.
func controlConn(f *os.File) (*net.UnixConn, error) {
	c, err := net.FileConn(f) // dups the fd
	if err != nil {
		return nil, err
	}
	uc, ok := c.(*net.UnixConn)
	if !ok {
		c.Close()
		return nil, errors.New("control: not a unix socket")
	}
	raw, err := uc.SyscallConn()
	if err != nil {
		uc.Close()
		return nil, err
	}
	typ := -1
	raw.Control(func(fd uintptr) {
		typ, _ = syscall.GetsockoptInt(int(fd), syscall.SOL_SOCKET, syscall.SO_TYPE)
	})
	if typ != syscall.SOCK_STREAM {
		uc.Close()
		return nil, errors.New("control: not a stream socket")
	}
	f.Close()
	return uc, nil
}
