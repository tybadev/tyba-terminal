//go:build darwin || linux

package main

import (
	"bytes"
	"encoding/binary"
	"encoding/json"
	"errors"
	"io"
	"net/url"
)

// protoVersion is the version of the local protocol with the core. The first
// frame on the control channel must be a hello carrying exactly this version.
const protoVersion = 1

// maxFrame caps the JSON body of every frame, in both directions.
const maxFrame = 16 << 10

// Error codes. Stable strings: the core matches on them. No free text, no
// paths, no detail from the tailnet goes back with an error.
const (
	// Fatal: the response is sent and the control channel is closed.
	errBadFrame           = "bad_frame"
	errFrameTooLarge      = "frame_too_large"
	errUnsupportedVersion = "unsupported_version"
	errNeedHello          = "need_hello"

	// Not fatal: the channel stays open.
	errUnknownOp        = "unknown_op"
	errBadArgs          = "bad_args"
	errNotUp            = "not_up"
	errAlreadyUp        = "already_up"
	errAlreadyListening = "already_listening"
	errTooManyConns     = "too_many_conns"
	errUpFailed         = "up_failed"
	errStatusFailed     = "status_failed"
	errListenFailed     = "listen_failed"
	errDialFailed       = "dial_failed"
	errWhoIsFailed      = "whois_failed"
	errLogoutFailed     = "logout_failed"
	errInternal         = "internal"
)

// protoError is a fatal protocol error carrying its code.
type protoError string

func (e protoError) Error() string { return string(e) }

// request is the only shape the core sends. Unknown fields are refused.
type request struct {
	ID         uint32 `json:"id"`
	Op         string `json:"op"`
	Proto      int    `json:"proto,omitempty"`
	Hostname   string `json:"hostname,omitempty"`
	ControlURL string `json:"control_url,omitempty"`
	Host       string `json:"host,omitempty"`
	Port       int    `json:"port,omitempty"`
}

// response answers one request, matched by id. id 0 means the request could
// not be read (fatal errors only).
type response struct {
	ID    uint32 `json:"id"`
	OK    bool   `json:"ok"`
	Error string `json:"error,omitempty"`
	Proto int    `json:"proto,omitempty"`
	// URL is the login URL exactly as the coordination server sent it.
	// UNTRUSTED TEXT: the core validates scheme and host before showing it.
	URL    *string `json:"url,omitempty"`
	Status *Status `json:"status,omitempty"`
	Peer   *Peer   `json:"peer,omitempty"`
	// FD says this frame carries one file descriptor (SCM_RIGHTS): the local
	// end of the byte stream for the tailnet connection described in Peer.
	FD bool `json:"fd,omitempty"`
}

// event is sent without a request. Today only "incoming", always with an fd.
type event struct {
	Event string `json:"event"`
	Peer  *Peer  `json:"peer"`
	FD    bool   `json:"fd"`
}

// Peer is what the tailnet says about the other end of a connection (WhoIs).
// It is information, not a decision: authorization belongs to the core.
type Peer struct {
	Login        string   `json:"login"`
	UserID       int64    `json:"user_id"`
	StableNodeID string   `json:"stable_node_id"`
	NodeName     string   `json:"node_name"`
	Tags         []string `json:"tags"`
	// Shared is true for a node shared in from another tailnet.
	Shared bool   `json:"shared"`
	Addr   string `json:"addr"`
}

// Status is the node state as the core sees it.
type Status struct {
	State string `json:"state"`
	Self  *Self  `json:"self,omitempty"`
	// authURL goes out only through login-url.
	authURL string
}

// Self identifies this node and its owner once logged in.
type Self struct {
	Login        string   `json:"login"`
	UserID       int64    `json:"user_id"`
	StableNodeID string   `json:"stable_node_id"`
	DNSName      string   `json:"dns_name"`
	IPs          []string `json:"ips"`
}

// readFrame reads one length-prefixed frame: 4 bytes big-endian length, then
// that many bytes of JSON.
func readFrame(r io.Reader) ([]byte, error) {
	var hdr [4]byte
	if _, err := io.ReadFull(r, hdr[:]); err != nil {
		return nil, err
	}
	n := binary.BigEndian.Uint32(hdr[:])
	if n == 0 {
		return nil, protoError(errBadFrame)
	}
	if n > maxFrame {
		return nil, protoError(errFrameTooLarge)
	}
	buf := make([]byte, n)
	if _, err := io.ReadFull(r, buf); err != nil {
		if errors.Is(err, io.EOF) {
			err = io.ErrUnexpectedEOF
		}
		return nil, err
	}
	return buf, nil
}

// encodeFrame marshals v and prefixes its length.
func encodeFrame(v any) ([]byte, error) {
	body, err := json.Marshal(v)
	if err != nil {
		return nil, err
	}
	if len(body) > maxFrame {
		return nil, protoError(errFrameTooLarge)
	}
	out := make([]byte, 4, 4+len(body))
	binary.BigEndian.PutUint32(out, uint32(len(body)))
	return append(out, body...), nil
}

// decodeRequest parses one request strictly: one JSON object, no unknown
// fields, nothing after it, id >= 1.
func decodeRequest(b []byte) (request, error) {
	var req request
	dec := json.NewDecoder(bytes.NewReader(b))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&req); err != nil {
		return request{}, protoError(errBadFrame)
	}
	if _, err := dec.Token(); err != io.EOF {
		return request{}, protoError(errBadFrame)
	}
	if req.ID == 0 {
		return request{}, protoError(errBadFrame)
	}
	return req, nil
}

// validHostname accepts one DNS label in lowercase: what the core generates
// (tyba-<random>) or what the person renames it to.
func validHostname(s string) bool {
	if len(s) == 0 || len(s) > 63 || s[0] == '-' || s[len(s)-1] == '-' {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !(c >= 'a' && c <= 'z' || c >= '0' && c <= '9' || c == '-') {
			return false
		}
	}
	return true
}

// validControlURL accepts empty (Tailscale's default) or a plain https URL
// (Headscale). The core validates it too; this is defense in depth.
func validControlURL(s string) bool {
	if s == "" {
		return true
	}
	if len(s) > 2048 {
		return false
	}
	u, err := url.Parse(s)
	return err == nil && u.Scheme == "https" && u.Host != "" && u.User == nil &&
		u.RawQuery == "" && u.Fragment == "" && u.Opaque == ""
}

// validDialHost accepts a tailnet name or IP: letters, digits, '.', '-', ':'.
func validDialHost(s string) bool {
	if len(s) == 0 || len(s) > 253 {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' || c >= '0' && c <= '9' ||
			c == '.' || c == '-' || c == ':') {
			return false
		}
	}
	return true
}

func validPort(p int) bool { return p >= 1 && p <= 65535 }
