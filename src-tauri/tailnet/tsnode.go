//go:build darwin || linux

package main

import (
	"context"
	"errors"
	"net"
	"strconv"
	"strings"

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
		// AdvertiseTags stay empty, and main refuses to start with any TS_*
		// in the env: login is always interactive, through the URL.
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
	if t := st.CurrentTailnet; t != nil {
		out.magicDNSSuffix = strings.Trim(t.MagicDNSSuffix, ".")
	}
	if p := st.Self; p != nil && p.ID != "" {
		self := &Self{
			UserID:       int64(p.UserID),
			StableNodeID: string(p.ID),
			DNSName:      p.DNSName,
			IPs:          []string{},
			KeyExpiry:    p.KeyExpiry,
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

// Dial connects only inside the tailnet. The server already refused hosts
// outside it by syntax, but tsnet's Dial still goes to the host network for an
// IP that is not a peer, or for a name its MagicDNS does not know (or that an
// extra record points elsewhere). So the address is planned first and must be
// a tailnet IP of a peer; the dial then goes to that IP, resolving nothing
// twice.
func (n *tsNode) Dial(ctx context.Context, host string, port int) (net.Conn, error) {
	d, ok := n.srv.Sys().Dialer.GetOK()
	if !ok {
		return nil, errors.New("dial: no dialer")
	}
	ipp, via, err := d.UserDialPlan(ctx, "tcp", net.JoinHostPort(host, strconv.Itoa(port)))
	if err != nil {
		return nil, err
	}
	if !via || !isTailnetIP(ipp.Addr()) {
		return nil, errors.New("dial: not a tailnet peer")
	}
	return n.srv.Dial(ctx, "tcp", ipp.String())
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

func (n *tsNode) StartLogin(ctx context.Context) error { return n.lc.StartLoginInteractive(ctx) }

func (n *tsNode) Logout(ctx context.Context) error { return n.lc.Logout(ctx) }

func (n *tsNode) Close() error { return n.srv.Close() }
