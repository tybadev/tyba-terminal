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
	exitBuild    = 5
	exitEnv      = 6
)

// omitted lists the tsnet features that must be compiled out, each with
// -tags ts_omit_<name>. The binary refuses to start if any is in. Why each
// one, and what stays in, is in README.md.
var omitted = []struct {
	name string
	has  bool
}{
	{"logtail", buildfeatures.HasLogTail},             // upload to log.tailscale.com
	{"peerapiserver", buildfeatures.HasPeerAPIServer}, // HTTP server on every interface (macOS)
	{"debug", buildfeatures.HasDebug},                 // c2n and peerapi debug handlers
	{"c2n", buildfeatures.HasC2N},                     // HTTP handlers the coordinator calls
	{"netlog", buildfeatures.HasNetLog},               // flow logs upload
	{"serve", buildfeatures.HasServe},
	{"webclient", buildfeatures.HasWebClient},
	{"ssh", buildfeatures.HasSSH},
	{"taildrop", buildfeatures.HasTaildrop},
	{"drive", buildfeatures.HasDrive},
	{"relayserver", buildfeatures.HasRelayServer},
	{"portlist", buildfeatures.HasPortList}, // reports the host's open ports
	{"capture", buildfeatures.HasCapture},
}

// builtWith returns the features of omitted that are still in this build.
func builtWith() []string {
	var in []string
	for _, f := range omitted {
		if f.has {
			in = append(in, f.name)
		}
	}
	return in
}

func main() { os.Exit(realMain(os.Args[1:])) }

func realMain(args []string) int {
	syscall.Umask(0o077)

	// Servers and uploads tsnet would start on its own are compiled out:
	// silencing Logf/UserLogf does not stop the logtail (spike T0), and the
	// peerapi listens on every interface on macOS.
	if in := builtWith(); len(in) > 0 {
		return die(exitBuild, "built_without_ts_omit_"+in[0])
	}
	// envknob reads TS_* at package init, so removing them now is too late:
	// refuse instead. The core spawns this binary with an empty environment.
	if tsEnv(os.Environ()) {
		return die(exitEnv, "ts_env")
	}
	// And the knob too, in case some path still reads it.
	envknob.SetNoLogsNoSupport()

	fs := flag.NewFlagSet("tyba-tailnet", flag.ContinueOnError)
	fs.SetOutput(io.Discard)
	state := fs.String("state", "", "")
	if err := fs.Parse(args); err != nil || fs.NArg() != 0 || *state == "" {
		return die(exitUsage, "usage")
	}
	ctl, err := controlConn(os.Stdin)
	if err != nil {
		return die(exitControl, "control_channel")
	}
	if err := checkStateDir(*state); err != nil {
		ctl.Close()
		return die(exitStateDir, "state_dir")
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

// tsEnv says whether env has any TS_* or TSNET_* variable: credentials
// (TS_AUTHKEY, TS_AUTH_KEY, TS_CLIENT_SECRET, TS_CLIENT_ID, TS_ID_TOKEN,
// TS_AUDIENCE), TS_CONTROL_URL, TSNET_FORCE_LOGIN or any envknob knob.
func tsEnv(env []string) bool {
	for _, kv := range env {
		k, _, _ := strings.Cut(kv, "=")
		if strings.HasPrefix(k, "TS_") || strings.HasPrefix(k, "TSNET_") {
			return true
		}
	}
	return false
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
