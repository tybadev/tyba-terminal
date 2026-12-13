//go:build darwin || linux

package main

import (
	"context"
	"errors"
	"net"
	"strconv"

	"tailscale.com/client/local"
	"tailscale.com/tsnet"
)

// tsNode is the real node: tsnet in userspace (gVisor netstack), no TUN, no
// root. Only Start, Listen, Dial, WhoIs, Status and Logout are used: never
// Funnel, ListenTLS, serve, Loopback, the web client or advertised routes.
type tsNode struct {
	srv *tsnet.Server
	lc  *local.Client
}

func newTSNode(dir, hostname, controlURL string) (node, error) {
	silent := func(string, ...any) {}
	srv := &tsnet.Server{
		Dir:          dir,
		Hostname:     hostname,
		ControlURL:   controlURL,
		Ephemeral:    false, // persistent: pairing pins the StableNodeID
		RunWebClient: false,
		Logf:         silent,
		UserLogf:     silent,
		// AuthKey, ClientSecret, ClientID, IDToken, Audience and
		// AdvertiseTags stay empty, and the matching env vars were removed in
		// main: login is always interactive, through the URL.
	}
	if err := srv.Start(); err != nil {
		srv.Close()
		return nil, err
	}
	lc, err := srv.LocalClient()
	if err != nil {
		srv.Close()
		return nil, err
	}
	return &tsNode{srv: srv, lc: lc}, nil
}

func (n *tsNode) Status(ctx context.Context) (*Status, error) {
	st, err := n.lc.StatusWithoutPeers(ctx)
	if err != nil {
		return nil, err
	}
	out := &Status{State: st.BackendState, authURL: st.AuthURL}
	if p := st.Self; p != nil && p.ID != "" {
		self := &Self{
			UserID:       int64(p.UserID),
			StableNodeID: string(p.ID),
			DNSName:      p.DNSName,
			IPs:          []string{},
		}
		if u, ok := st.User[p.UserID]; ok {
			self.Login = u.LoginName
		}
		for _, ip := range p.TailscaleIPs {
			self.IPs = append(self.IPs, ip.String())
		}
		out.Self = self
	}
	return out, nil
}

func (n *tsNode) Listen(port int) (net.Listener, error) {
	return n.srv.Listen("tcp", ":"+strconv.Itoa(port))
}

func (n *tsNode) Dial(ctx context.Context, host string, port int) (net.Conn, error) {
	return n.srv.Dial(ctx, "tcp", net.JoinHostPort(host, strconv.Itoa(port)))
}

func (n *tsNode) WhoIs(ctx context.Context, addr string) (*Peer, error) {
	r, err := n.lc.WhoIs(ctx, addr)
	if err != nil {
		return nil, err
	}
	if r.Node == nil || r.UserProfile == nil {
		return nil, errors.New("whois: incomplete")
	}
	name := r.Node.ComputedName
	if name == "" {
		name = r.Node.Name
	}
	return &Peer{
		Login:        r.UserProfile.LoginName,
		UserID:       int64(r.UserProfile.ID),
		StableNodeID: string(r.Node.StableID),
		NodeName:     name,
		Tags:         append([]string{}, r.Node.Tags...),
		Shared:       r.Node.Sharer != 0,
		Addr:         addr,
	}, nil
}

func (n *tsNode) Logout(ctx context.Context) error { return n.lc.Logout(ctx) }

func (n *tsNode) Close() error { return n.srv.Close() }
