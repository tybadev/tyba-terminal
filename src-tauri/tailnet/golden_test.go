//go:build darwin || linux

package main

import (
	"encoding/json"
	"os"
	"reflect"
	"sort"
	"strings"
	"testing"
	"time"
)

// The protocol contract shared with the core: testdata/proto_v1_golden.json is
// read here (the server produces exactly these frames) and by the Rust tests
// (the client accepts exactly these). A field added to a Go type without an
// example in the golden fails TestGoldenCoversEveryField.

type golden struct {
	Responses map[string]json.RawMessage `json:"responses"`
	Events    map[string]json.RawMessage `json:"events"`
}

func readGolden(t *testing.T) golden {
	t.Helper()
	b, err := os.ReadFile("testdata/proto_v1_golden.json")
	if err != nil {
		t.Fatal(err)
	}
	var g golden
	dec := json.NewDecoder(strings.NewReader(string(b)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&g); err != nil {
		t.Fatal(err)
	}
	return g
}

func goldenValues() (map[string]response, map[string]event) {
	url := func(s string) *string { return &s }
	expiry := time.Date(2027, 6, 1, 0, 0, 0, 0, time.UTC)
	self := func(exp *time.Time, ips []string) *Self {
		return &Self{Login: "owner@example.com", UserID: 7, StableNodeID: "nSynth1",
			DNSName: "tyba-abc123.example.ts.net.", IPs: ips, KeyExpiry: exp}
	}
	peer := func(tags []string, shared bool) *Peer {
		return &Peer{Login: "owner@example.com", UserID: 7, StableNodeID: "nPeer1",
			NodeName: "laptop", Tags: tags, Shared: shared, Addr: "100.64.0.2:41641"}
	}
	return map[string]response{
		"hello":               {ID: 1, OK: true, Proto: protoVersion},
		"unsupported_version": {ID: 1, Error: errUnsupportedVersion, Proto: protoVersion},
		"fatal":               {Error: errBadFrame},
		"error":               {ID: 2, Error: errNotUp},
		"up":                  {ID: 3, OK: true},
		"status_needs_login":  {ID: 4, OK: true, Status: &Status{State: "NeedsLogin"}},
		"status_running": {ID: 5, OK: true, Status: &Status{State: "Running",
			Self: self(&expiry, []string{"100.64.0.1", "fd7a:115c:a1e0::1"})}},
		"status_running_no_expiry": {ID: 6, OK: true, Status: &Status{State: "Running",
			Self: self(nil, []string{})}},
		"login_url":       {ID: 7, OK: true, URL: url("https://login.tailscale.com/a/synthetic")},
		"login_url_empty": {ID: 8, OK: true, URL: url("")},
		"dial":            {ID: 9, OK: true, Peer: peer([]string{"tag:dev"}, false), FD: true},
	}, map[string]event{
		"incoming": {Event: "incoming", Peer: peer([]string{}, true), FD: true},
	}
}

// canon re-encodes JSON so key order and spacing do not matter.
func canon(t *testing.T, b []byte) string {
	t.Helper()
	var v any
	if err := json.Unmarshal(b, &v); err != nil {
		t.Fatal(err)
	}
	out, _ := json.Marshal(v)
	return string(out)
}

func sameKeys[V any](t *testing.T, what string, a map[string]json.RawMessage, b map[string]V) {
	t.Helper()
	var ka, kb []string
	for k := range a {
		ka = append(ka, k)
	}
	for k := range b {
		kb = append(kb, k)
	}
	sort.Strings(ka)
	sort.Strings(kb)
	if !reflect.DeepEqual(ka, kb) {
		t.Fatalf("%s: golden has %v, Go has %v", what, ka, kb)
	}
}

func TestGoldenIsWhatTheServerEncodes(t *testing.T) {
	g := readGolden(t)
	resps, evs := goldenValues()
	sameKeys(t, "responses", g.Responses, resps)
	sameKeys(t, "events", g.Events, evs)
	check := func(name string, v any, want json.RawMessage) {
		frame, err := encodeFrame(v)
		if err != nil {
			t.Fatalf("%s: %v", name, err)
		}
		if got, w := canon(t, frame[4:]), canon(t, want); got != w {
			t.Errorf("%s:\n got  %s\n want %s", name, got, w)
		}
	}
	for name, r := range resps {
		check(name, r, g.Responses[name])
	}
	for name, e := range evs {
		check(name, e, g.Events[name])
	}
}

// jsonFields lists the JSON names of t's exported, tagged fields.
func jsonFields(t reflect.Type) []string {
	var out []string
	for i := 0; i < t.NumField(); i++ {
		name, _, _ := strings.Cut(t.Field(i).Tag.Get("json"), ",")
		if name != "" && name != "-" {
			out = append(out, name)
		}
	}
	sort.Strings(out)
	return out
}

// seen collects the keys used in the golden for one object shape.
func seen(objs []map[string]any) []string {
	m := map[string]bool{}
	for _, o := range objs {
		for k := range o {
			m[k] = true
		}
	}
	var out []string
	for k := range m {
		out = append(out, k)
	}
	sort.Strings(out)
	return out
}

func TestGoldenCoversEveryField(t *testing.T) {
	g := readGolden(t)
	decode := func(raws map[string]json.RawMessage) []map[string]any {
		var out []map[string]any
		for _, r := range raws {
			var m map[string]any
			if err := json.Unmarshal(r, &m); err != nil {
				t.Fatal(err)
			}
			out = append(out, m)
		}
		return out
	}
	resps, evs := decode(g.Responses), decode(g.Events)
	var statuses, selves, peers []map[string]any
	for _, r := range resps {
		if st, ok := r["status"].(map[string]any); ok {
			statuses = append(statuses, st)
			if s, ok := st["self"].(map[string]any); ok {
				selves = append(selves, s)
			}
		}
		if p, ok := r["peer"].(map[string]any); ok {
			peers = append(peers, p)
		}
	}
	for _, e := range evs {
		if p, ok := e["peer"].(map[string]any); ok {
			peers = append(peers, p)
		}
	}
	for _, c := range []struct {
		name string
		typ  any
		objs []map[string]any
	}{
		{"response", response{}, resps},
		{"event", event{}, evs},
		{"Status", Status{}, statuses},
		{"Self", Self{}, selves},
		{"Peer", Peer{}, peers},
	} {
		want := jsonFields(reflect.TypeOf(c.typ))
		if got := seen(c.objs); !reflect.DeepEqual(got, want) {
			t.Errorf("%s: golden uses %v, Go type has %v: update testdata/proto_v1_golden.json and the Rust side", c.name, got, want)
		}
	}
}
