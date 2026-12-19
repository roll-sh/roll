// Package secrets is a client for roll secrets (docs/secrets.md, "Consumption"): an environment's
// values, the runtime resolve (sealed to a key only this process holds, if asked), the digest that
// changes when the values would, a watch that follows it, one key's record and stored value, and
// one key's writes. It mirrors @roll/secrets.
//
// A client holds a roll token (`rlt_…`, roll-access's) with a rule on one project, the operator
// token, the short-lived token a workload identity's login gives (Login, LoginWithIdentity,
// FromEnv), or a person's own sign-in (a connection they signed in themselves: `roll login`'s
// `rlo_…`). Only that last one reads the person's personal overrides in Values (docs/secrets.md,
// "Secrets"); Set and Delete act on the shared value.
package secrets

import (
	"bytes"
	"context"
	"crypto/ecdh"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"math/rand/v2"
	"net"
	"net/http"
	"net/url"
	"os"
	"slices"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// Client reads one project's secrets.
type Client struct {
	// API is rolld's API, e.g. https://api.roll.example (no trailing /v1).
	API string
	// Token is a roll token with a rule on the project, a person's own sign-in, or the operator
	// token.
	Token string
	// Project is the project's id (prj_…). A token with a rule on one project knows it, so it may
	// be left empty.
	Project string
	// HTTP is the client requests go through (default: one with a 60 s timeout). A redirect is
	// never followed, whatever its CheckRedirect says: the 3xx is answered as an *Error.
	HTTP *http.Client
	// CacheTTL keeps Values answers this long and answers from memory meanwhile; after that it asks
	// again with the answer's digest and every key's stamp (`…/values/delta`): an unchanged folder
	// costs what a 304 does, and a changed one only its changed keys. A folder holding dynamic
	// credentials is never kept (they end with their lease). Zero: off.
	CacheTTL time.Duration
	// CacheSize caps how many folders CacheTTL keeps; past it, the one read longest ago goes. Zero:
	// no cap.
	CacheSize int
	// Now is the clock CacheTTL is measured with (for tests); time.Now when nil.
	Now func() time.Time
	// Retries is how many times a read (a GET) is tried again when roll didn't answer or answered
	// 5xx, after 250 ms and then 500 ms (with jitter), as every roll client does; never a write, and
	// never a 4xx. Zero: the default, 2; negative: none.
	Retries int
	// InsecureHTTP lets API be plain http:// on another machine, the token in the clear (a network
	// you trust; ROLL_INSECURE_HTTP=1 in the environment does too). Without it, only https:// or
	// loopback: any request is an *Error (400, `config`), as every roll client does.
	InsecureHTTP bool

	once    sync.Mutex
	project string
	// login renews the token of a client a workload identity's login made.
	login *relogin

	cacheMu sync.Mutex
	cache   map[string]cached
	// noDelta: a rolld without `…/values/delta`; reads are full (conditional, with CacheTTL).
	noDelta atomic.Bool
	// seq is read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest
	// `X-Roll-Seq` an answer carried, sent back as `X-Roll-Min-Seq`, so a read region never answers
	// older than what this client wrote or read.
	seq atomic.Uint64
}

// cached is a Values answer kept by CacheTTL, with its digest and stamps, and when it was asked.
type cached struct {
	held
	at time.Time
}

// Problem is a key that didn't resolve (a reference to nothing, a cycle, a link that failed).
type Problem struct {
	Key     string `json:"key"`
	Problem string `json:"problem"`
}

// Values are an environment's values. Dynamic keys hold a short-lived credential that ends with
// its lease (Leases; Renew keeps it); Linked keys come from a link to a resource, whose address a
// container network may need rewritten. Followed keys link a resource a preview branched: they
// aren't in Values, and roll previews sets them from its branch.
type Values struct {
	Values   map[string]string `json:"values"`
	Problems []Problem         `json:"problems"`
	Leases   []string          `json:"leases"`
	// LeaseEnds says when each of Leases ends (ms), as the lease list's expires_at; empty from a
	// server before it.
	LeaseEnds map[string]int64 `json:"lease_ends,omitempty"`
	Dynamic   []string         `json:"dynamic"`
	Linked    []string         `json:"linked"`
	Followed  []Followed       `json:"followed,omitempty"`
	// Links are the Linked keys with what each links (the provider's resource kind and the
	// resource; names only).
	Links []Link `json:"links,omitempty"`
	// Plain are the Linked keys whose link field isn't a credential (a host, a port): a log may show
	// them. Every other value is a secret.
	Plain []string `json:"plain,omitempty"`
	// Withheld are sensitive keys left out: only roll's runtimes and syncs read them.
	Withheld []string `json:"withheld,omitempty"`
	// Sensitive are sensitive keys included (a runtime's read): never show them.
	Sensitive []string `json:"sensitive,omitempty"`
	// Digest is the folder's digest the values were read against, when the read asked for it (a
	// cached or delta read does).
	Digest string `json:"digest,omitempty"`
}

// String names the keys only, never a value: a Values printed or logged with %v or %+v.
func (v Values) String() string {
	keys := make([]string, 0, len(v.Values))
	for k := range v.Values {
		keys = append(keys, k)
	}
	sort.Strings(keys)
	return fmt.Sprintf("Values{keys: %v, problems: %d, leases: %d}", keys, len(v.Problems), len(v.Leases))
}

// GoString is String, for %#v.
func (v Values) GoString() string { return v.String() }

// Format is String under every verb (%d, %x… too).
func (v Values) Format(f fmt.State, _ rune) { _, _ = io.WriteString(f, v.String()) }

// LogValue is String, for log/slog's handlers (a JSON handler would print every value).
func (v Values) LogValue() slog.Value { return slog.StringValue(v.String()) }

// String never shows the token: a Client printed or logged with %v or %+v.
func (c *Client) String() string {
	return fmt.Sprintf("Client{API: %q, Project: %q}", c.API, c.Project)
}

// GoString is String, for %#v.
func (c *Client) GoString() string { return c.String() }

// Format is String under every verb.
func (c *Client) Format(f fmt.State, _ rune) { _, _ = io.WriteString(f, c.String()) }

// Followed is a key left out because it links a resource the environment's preview branched.
type Followed struct {
	Name   string `json:"name"`
	Kind   string `json:"kind"`
	Parent string `json:"parent"`
	Field  string `json:"field"`
}

// Link is a linked key and what it links: the provider's resource kind and the resource.
type Link struct {
	Name string `json:"name"`
	Kind string `json:"kind"`
	Ref  string `json:"ref"`
}

// Lease is a dynamic credential's lease.
type Lease struct {
	ID        string `json:"id"`
	Env       string `json:"environment"`
	Path      string `json:"path"`
	Key       string `json:"key"`
	Kind      string `json:"kind"`
	Consumer  string `json:"consumer"`
	IssuedAt  int64  `json:"issued_at"`
	ExpiresAt int64  `json:"expires_at"`
	RevokedAt *int64 `json:"revoked_at"`
}

// Error is an answer that wasn't a success: its status, roll's code (`forbidden`, `unresolved`…)
// and message. It never holds a value. No answer at all (the network, a timeout) is Status 0 with
// the code `io` or `timeout` and the transport's error in Err, as in the other clients; a context
// the caller cancelled stays its own error.
type Error struct {
	Status  int
	Code    string
	Message string
	// RetryAfter is a 429's Retry-After, when it gave one in seconds.
	RetryAfter time.Duration
	// Err is the transport's error, when roll didn't answer.
	Err error
}

func (e *Error) Error() string { return e.Message }

// Unwrap is the transport's error, when roll didn't answer.
func (e *Error) Unwrap() error { return e.Err }

// unanswered is a request that got no answer as an *Error, named by its kind only (never the URL
// or a token).
func unanswered(err error) *Error {
	var t interface{ Timeout() bool }
	if errors.As(err, &t) && t.Timeout() {
		return &Error{Code: "timeout", Message: "roll secrets didn't answer in time", Err: err}
	}
	inner := err
	var ue *url.Error
	if errors.As(err, &ue) {
		inner = ue.Err
	}
	return &Error{Code: "io", Message: fmt.Sprintf("roll secrets didn't answer: %T", inner), Err: err}
}

const retryWait = 250 * time.Millisecond

// PlainHTTPElsewhere is whether api is plain http:// to anything but this machine: a token sent
// there crosses the network in the clear.
func PlainHTTPElsewhere(api string) bool {
	u, err := url.Parse(api)
	if err != nil || !strings.EqualFold(u.Scheme, "http") {
		return false
	}
	host := strings.ToLower(u.Hostname())
	if host == "localhost" {
		return false
	}
	ip := net.ParseIP(host)
	return ip == nil || !ip.IsLoopback()
}

func insecureFromEnv() bool {
	switch strings.ToLower(strings.TrimSpace(os.Getenv("ROLL_INSECURE_HTTP"))) {
	case "1", "true", "yes":
		return true
	}
	return false
}

// do sends req, a read tried again Retries times when roll didn't answer or answered 5xx.
func (c *Client) do(req *http.Request) (*http.Response, error) {
	if !c.InsecureHTTP && PlainHTTPElsewhere(c.API) && !insecureFromEnv() {
		return nil, &Error{Status: 400, Code: "config", Message: c.API + " is plain http:// to another machine: the token would cross the network in the clear. Use https://, or InsecureHTTP (ROLL_INSECURE_HTTP=1) on a network you trust"}
	}
	h := noRedirects(c.HTTP)
	tries := c.Retries
	if tries == 0 {
		tries = 2
	}
	read := req.Method == http.MethodGet
	if s := c.seq.Load(); s != 0 {
		req.Header.Set("X-Roll-Min-Seq", strconv.FormatUint(s, 10))
	}
	for n := 0; ; n++ {
		last := !read || n >= tries
		res, err := h.Do(req)
		if err == nil {
			c.saw(res.Header.Get("X-Roll-Seq"), res.Header.Get("X-Roll-Region") == "")
		}
		switch {
		case err != nil && req.Context().Err() != nil:
			return nil, err
		case err != nil && last:
			return nil, unanswered(err)
		case err == nil && !read:
			return res, nil
		case err == nil && (res.StatusCode < 500 || last):
			// A read's answer is read here, so one cut short is tried again like no answer.
			data, rerr := readAnswer(res.Body)
			res.Body.Close()
			switch {
			case rerr == nil:
				res.Body = io.NopCloser(bytes.NewReader(data))
				return res, nil
			case req.Context().Err() != nil:
				return nil, req.Context().Err()
			case last || rerr.Code == "too_large":
				return nil, rerr
			}
		case err == nil:
			_, _ = io.Copy(io.Discard, io.LimitReader(res.Body, 64<<10))
			res.Body.Close()
		}
		wait := time.Duration(float64(retryWait<<n) * (0.5 + rand.Float64()))
		select {
		case <-time.After(wait):
		case <-req.Context().Done():
			return nil, req.Context().Err()
		}
	}
}

// seqBack is how far behind the kept `X-Roll-Seq` the home's answer may be (a minute of beats; a
// home node's answer may trail another's by a beat or two): further back, its beacon went back.
const seqBack = 60

// saw keeps an answer's `X-Roll-Seq` when it's newer: one decimal number of 1 to 20 digits, as rolld
// takes it back; anything else is ignored. The home's answer (`home`: no `X-Roll-Region`) much
// further back replaces it: the home's beacon went back (a restore, a reset), and the kept one
// would send every read home.
func (c *Client) saw(h string, home bool) {
	if len(h) == 0 || len(h) > 20 || strings.TrimLeft(h, "0123456789") != "" {
		return
	}
	s, err := strconv.ParseUint(h, 10, 64)
	if err != nil {
		return
	}
	for {
		old := c.seq.Load()
		back := home && s < old && old-s > seqBack
		if (s <= old && !back) || c.seq.CompareAndSwap(old, s) {
			return
		}
	}
}

// defaultHTTP is what a Client without HTTP sends through.
var defaultHTTP = &http.Client{Timeout: 60 * time.Second}

// noRedirects is h (nil: defaultHTTP) never following a redirect. A followed 307 or 308 sends the
// body again wherever it points (a login's OIDC token, any host), and Go keeps the Authorization
// header on a redirect to the same host.
func noRedirects(h *http.Client) *http.Client {
	if h == nil {
		h = defaultHTTP
	}
	own := *h
	own.CheckRedirect = func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }
	return &own
}

// New is a client for api with token.
func New(api, token string) *Client {
	return &Client{API: api, Token: token}
}

func (c *Client) call(ctx context.Context, method, path string, body, out any) error {
	return c.authed(ctx, func(token string) error { return c.send(ctx, token, method, path, body, out) })
}

// authed runs do with the client's token. A logged-in client's is renewed first when it's ending,
// and when the server refuses it (revoked, ended early): one new login, then once more.
func (c *Client) authed(ctx context.Context, do func(token string) error) error {
	if c.login == nil {
		return do(c.Token)
	}
	token, err := c.login.token(ctx, c, "")
	if err != nil {
		return err
	}
	err = do(token)
	var e *Error
	if errors.As(err, &e) && e.Status == http.StatusUnauthorized {
		if token, err = c.login.token(ctx, c, token); err != nil {
			return err
		}
		return do(token)
	}
	return err
}

func (c *Client) send(ctx context.Context, token, method, path string, body, out any) error {
	var r io.Reader
	if body != nil {
		b, err := json.Marshal(body)
		if err != nil {
			return err
		}
		r = bytes.NewReader(b)
	}
	req, err := http.NewRequestWithContext(ctx, method, strings.TrimRight(c.API, "/")+path, r)
	if err != nil {
		return err
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if body != nil {
		req.Header.Set("Content-Type", "application/json")
	}
	res, err := c.do(req)
	if err != nil {
		return err
	}
	defer res.Body.Close()
	data, rerr := readAnswer(res.Body)
	if rerr != nil {
		return rerr
	}
	if res.StatusCode >= 300 {
		return failure(res, data)
	}
	if out == nil || len(data) == 0 {
		return nil
	}
	// A *string takes the answer as text (Export).
	if text, ok := out.(*string); ok {
		*text = string(data)
		return nil
	}
	if json.Unmarshal(data, out) != nil {
		return notJSON()
	}
	return nil
}

// notJSON is a success whose body doesn't parse (a proxy's page, a body cut short). The parser's
// error can quote the body (a byte of it, a number), so it's dropped, never wrapped.
func notJSON() *Error {
	return &Error{Code: "invalid", Message: "the answer isn't JSON"}
}

// failure is an answer that isn't a success as an *Error: roll's message and code, or the status.
func failure(res *http.Response, data []byte) *Error {
	var e struct {
		Error string `json:"error"`
		Code  string `json:"code"`
	}
	_ = json.Unmarshal(data, &e)
	if e.Error == "" {
		e.Error = res.Status
	}
	switch res.StatusCode {
	case http.StatusMovedPermanently, http.StatusFound, http.StatusSeeOther, http.StatusTemporaryRedirect, http.StatusPermanentRedirect:
		e.Code, e.Error = "redirect", "roll secrets answered "+res.Status+": a redirect is never followed (the token would go with it), so set the API's URL to where it points"
	}
	out := &Error{Status: res.StatusCode, Code: e.Code, Message: e.Error}
	if res.StatusCode == http.StatusTooManyRequests {
		if n, err := strconv.ParseUint(strings.TrimSpace(res.Header.Get("Retry-After")), 10, 32); err == nil {
			out.RetryAfter = time.Duration(n) * time.Second
		}
	}
	return out
}

// ProjectID is the project: as given, or the token's own (GET /v1/secrets/whoami).
func (c *Client) ProjectID(ctx context.Context) (string, error) {
	if c.Project != "" {
		return c.Project, nil
	}
	c.once.Lock()
	defer c.once.Unlock()
	if c.project != "" {
		return c.project, nil
	}
	var w struct {
		Project *string `json:"project"`
	}
	if err := c.call(ctx, http.MethodGet, "/v1/secrets/whoami", nil, &w); err != nil {
		return "", err
	}
	if w.Project == nil || *w.Project == "" {
		return "", &Error{Status: 400, Code: "project", Message: "this token isn't limited to one project: set Project"}
	}
	c.project = *w.Project
	return c.project, nil
}

func (c *Client) env(ctx context.Context, env string) (string, error) {
	p, err := c.ProjectID(ctx)
	if err != nil {
		return "", err
	}
	return "/v1/secrets/projects/" + url.PathEscape(p) + "/environments/" + url.PathEscape(env), nil
}

func query(path string) string {
	if path == "" {
		return ""
	}
	return "?path=" + url.QueryEscape(path)
}

// answerMax is the most of an answer the client reads.
const answerMax = 16 << 20

// readAnswer reads an answer of at most 16 MiB; a longer one is an *Error (`too_large`), never cut
// short, and a body that stops coming is one too (`io`, or `timeout`), as no answer is.
func readAnswer(r io.Reader) ([]byte, *Error) {
	data, err := io.ReadAll(io.LimitReader(r, answerMax+1))
	if err != nil {
		e := unanswered(err)
		if e.Code == "io" {
			e.Message = "roll secrets: the answer was cut off"
		}
		return nil, e
	}
	if len(data) > answerMax {
		return nil, &Error{Code: "too_large", Message: "roll secrets: the answer is over 16 MiB"}
	}
	return data, nil
}

func orRoot(path string) string {
	if path == "" {
		return "/"
	}
	return path
}

// ValuesOption changes what Values reads.
type ValuesOption func(*valuesOptions)

type valuesOptions struct{ noDynamic, unresolved bool }

// WithoutDynamic reads without issuing dynamic credentials (`dynamic=false`), for a reader that
// can't renew a lease: those keys are left out and named in Values.Dynamic, and such an answer can
// be kept by CacheTTL.
func WithoutDynamic() ValuesOption { return func(o *valuesOptions) { o.noDynamic = true } }

// Unresolved reads references as written (`resolve=false`) instead of their values.
func Unresolved() ValuesOption { return func(o *valuesOptions) { o.unresolved = true } }

// valuesQuery is `…/values`' query for path, format ("" for JSON) and opts.
func valuesQuery(path, format string, opts []ValuesOption) (string, valuesOptions) {
	var o valuesOptions
	for _, f := range opts {
		f(&o)
	}
	q := url.Values{}
	if path != "" {
		q.Set("path", path)
	}
	if format != "" {
		q.Set("format", format)
	}
	if o.unresolved {
		q.Set("resolve", "false")
	}
	if o.noDynamic {
		q.Set("dynamic", "false")
	}
	if len(q) == 0 {
		return "", o
	}
	return "?" + q.Encode(), o
}

// Values are env's values under path ("" for the root), references resolved (unless Unresolved).
func (c *Client) Values(ctx context.Context, env, path string, opts ...ValuesOption) (*Values, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return nil, err
	}
	q, o := valuesQuery(path, "", opts)
	if c.CacheTTL > 0 {
		v, err := c.cachedValues(ctx, e, q, o.noDynamic, o.unresolved)
		if err != nil {
			return nil, err
		}
		return v.clone(), nil
	}
	var v Values
	return &v, c.call(ctx, http.MethodGet, e+"/values"+q, nil, &v)
}

// Export is env's values under path as text in format: `dotenv`, `shell`, `json`, `yaml`, `docker`
// (an `--env-file`) or `kubernetes` (a Secret). CacheTTL never keeps it.
func (c *Client) Export(ctx context.Context, env, path, format string, opts ...ValuesOption) (string, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return "", err
	}
	q, _ := valuesQuery(path, format, opts)
	var text string
	return text, c.call(ctx, http.MethodGet, e+"/values"+q, nil, &text)
}

// Change is one change to an environment: its number in the project, who made it and when.
type Change struct {
	Seq         int64  `json:"seq"`
	Environment string `json:"environment"`
	Path        string `json:"path"`
	Message     string `json:"message"`
	By          string `json:"by"`
	At          int64  `json:"at"`
	Keys        int    `json:"keys"`
	Kind        string `json:"kind"`
}

// Secret is a key's record, never its value.
type Secret struct {
	ID        string   `json:"id"`
	Key       string   `json:"key"`
	Path      string   `json:"path"`
	Type      string   `json:"type"`
	Version   int64    `json:"version"`
	Comment   string   `json:"comment"`
	Tags      []string `json:"tags"`
	FP        string   `json:"fp"`
	UpdatedAt int64    `json:"updated_at"`
	UpdatedBy string   `json:"updated_by"`
	ExpiresAt *int64   `json:"expires_at"`
}

// SecretInfo is one key's record as a folder sees it, never its value.
type SecretInfo struct {
	Key     string
	Path    string
	Type    string
	Version int64
	Comment string
	Tags    []string
	// LinkKind is the kind of the link the value comes from (postgres, github…); "" for a value
	// stored in roll.
	LinkKind  string
	Source    Source
	UpdatedAt int64
	UpdatedBy string
	ExpiresAt *int64
}

// Source is where a key's record comes from: Kind "own" (set in the folder itself), "base" (the
// environment's base, Environment) or "import" (an imported folder: Environment and Path, and
// Project when another project shares it).
type Source struct {
	Kind        string `json:"kind"`
	Environment string `json:"environment,omitempty"`
	Path        string `json:"path,omitempty"`
	Project     string `json:"project,omitempty"`
}

// Secret is key's record as path's folder ("" for the root) sees it, without its value: its
// version, comment, link kind and where it's set (Source: its own, a base's or an import's). nil,
// with no error, when the folder has no such key.
func (c *Client) Secret(ctx context.Context, env, path, key string) (*SecretInfo, error) {
	u, err := c.secretURL(ctx, env, path, key)
	if err != nil {
		return nil, err
	}
	var s struct {
		Key     string   `json:"key"`
		Path    string   `json:"path"`
		Type    string   `json:"type"`
		Version int64    `json:"version"`
		Comment string   `json:"comment"`
		Tags    []string `json:"tags"`
		Link    *struct {
			Kind string `json:"kind"`
		} `json:"link"`
		Source    Source `json:"source"`
		UpdatedAt int64  `json:"updated_at"`
		UpdatedBy string `json:"updated_by"`
		ExpiresAt *int64 `json:"expires_at"`
	}
	if err := c.call(ctx, http.MethodGet, u, nil, &s); err != nil {
		var e *Error
		if errors.As(err, &e) && e.Status == http.StatusNotFound {
			return nil, nil
		}
		return nil, err
	}
	info := &SecretInfo{Key: s.Key, Path: s.Path, Type: s.Type, Version: s.Version, Comment: s.Comment, Tags: s.Tags, Source: s.Source, UpdatedAt: s.UpdatedAt, UpdatedBy: s.UpdatedBy, ExpiresAt: s.ExpiresAt}
	if s.Link != nil {
		info.LinkKind = s.Link.Kind
	}
	return info, nil
}

// StoredValue is key's value as stored, references left as written (`resolve=false`). It's a
// reveal: the token needs `reveal`, the read is audited, and CacheTTL never keeps it. A linked
// key's value still comes from its link. A key that doesn't read (sensitive, a link that failed)
// is an *Error with the Code `unresolved`; errors never hold the value.
func (c *Client) StoredValue(ctx context.Context, env, path, key string) (string, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return "", err
	}
	q := query(path)
	if q == "" {
		q = "?resolve=false"
	} else {
		q += "&resolve=false"
	}
	var r struct {
		Value    *string   `json:"value"`
		Problems []Problem `json:"problems"`
	}
	if err := c.call(ctx, http.MethodGet, e+"/secrets/"+url.PathEscape(key)+"/value"+q, nil, &r); err != nil {
		return "", err
	}
	if len(r.Problems) > 0 {
		return "", &Error{Status: 409, Code: "unresolved", Message: key + " doesn't read: " + r.Problems[0].Problem}
	}
	if r.Value == nil {
		return "", &Error{Status: 502, Message: "the answer for " + key + " has no value"}
	}
	return *r.Value, nil
}

// Written is what a write answers: the change (nil when nothing changed) and the key now.
type Written struct {
	Change   *Change  `json:"change"`
	Secret   *Secret  `json:"secret"`
	Warnings []string `json:"warnings"`
}

// Deleted is what Delete answers: Deleted is false when the key wasn't there.
type Deleted struct {
	Deleted bool
	Change  *Change
}

// SetOptions are Set's optional fields.
type SetOptions struct {
	// Comment replaces the key's comment; nil keeps it.
	Comment *string
	// Message is the change's.
	Message string
}

func (c *Client) secretURL(ctx context.Context, env, path, key string) (string, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return "", err
	}
	return e + "/secrets/" + url.PathEscape(key) + query(path), nil
}

// dropCache forgets every kept Values answer: a write may change any of them (a reference or an
// import elsewhere may follow the key).
func (c *Client) dropCache() {
	c.cacheMu.Lock()
	c.cache = nil
	c.cacheMu.Unlock()
}

// Set sets key to value in path's folder ("" for the root), replacing a link the key had. The same
// value again writes nothing (Written.Change is nil). A protected environment, or a folder that
// needs approval, is an *Error with the Code `approval_required` (open a change request instead).
// Errors never hold the value. Drops the kept Values answers.
func (c *Client) Set(ctx context.Context, env, path, key, value string, o SetOptions) (*Written, error) {
	u, err := c.secretURL(ctx, env, path, key)
	if err != nil {
		return nil, err
	}
	body := map[string]any{"value": value, "link": nil}
	if o.Comment != nil {
		body["comment"] = *o.Comment
	}
	if o.Message != "" {
		body["message"] = o.Message
	}
	defer c.dropCache()
	var w Written
	if err := c.call(ctx, http.MethodPut, u, body, &w); err != nil {
		return nil, err
	}
	return &w, nil
}

// Delete deletes key from path's folder. A key that isn't there (or only shows through a base or
// an import) is Deleted false, not an error; `approval_required` as for Set. Drops the kept Values
// answers.
func (c *Client) Delete(ctx context.Context, env, path, key string) (*Deleted, error) {
	u, err := c.secretURL(ctx, env, path, key)
	if err != nil {
		return nil, err
	}
	defer c.dropCache()
	var w Written
	if err := c.call(ctx, http.MethodDelete, u, nil, &w); err != nil {
		var e *Error
		if errors.As(err, &e) && e.Status == http.StatusNotFound {
			return &Deleted{}, nil
		}
		return nil, err
	}
	return &Deleted{Deleted: true, Change: w.Change}, nil
}

// freshValues is Values without CacheTTL (a watch that saw the digest move reads anew); a kept
// answer for the folder goes.
func (c *Client) freshValues(ctx context.Context, env, path string) (*Values, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return nil, err
	}
	var v Values
	if err := c.call(ctx, http.MethodGet, e+"/values"+query(path), nil, &v); err != nil {
		return nil, err
	}
	c.cacheMu.Lock()
	delete(c.cache, e+"/values"+query(path))
	c.cacheMu.Unlock()
	return &v, nil
}

// held is a folder's last answer with every key's stamp, so a read after a change asks only for
// what changed (`…/values/delta`, docs/secrets.md "Delta reads"): what a watch keeps, and what
// CacheTTL keeps.
type held struct {
	values *Values
	digest string
	basis  string
	stamps map[string]string
	// off: the folder's claim is past what rolld takes (a 413); its reads are full.
	off bool
}

// deltaAnswer is `…/values/delta`'s answer: the full set (Delta false), or the keys that changed
// since the answer held, the names it no longer has, and the changed keys' stamps.
type deltaAnswer struct {
	Values
	Delta   bool              `json:"delta"`
	Digest  string            `json:"digest"`
	Basis   string            `json:"basis"`
	Removed []string          `json:"removed"`
	Stamps  map[string]string `json:"stamps"`
}

// errNoRoute is a rolld without `…/values/delta`, and errTooBig a claim past what it takes: both
// read in full instead.
var (
	errNoRoute = errors.New("rolld has no delta reads")
	errTooBig  = errors.New("the claim is past what rolld takes")
)

// readDelta asks u (`…/values/delta?…`) for what changed since the answer h holds and merges it
// in, leaving the new answer in h: the full set when h holds nothing it may claim (nothing yet,
// problems, no basis) or when rolld answers it. On any failure h holds nothing, so the next claim
// asks for the full set.
func (c *Client) readDelta(ctx context.Context, u string, h *held) (*Values, error) {
	claim := map[string]any{}
	if h.values != nil && h.basis != "" && len(h.values.Problems) == 0 {
		claim = map[string]any{"digest": h.digest, "basis": h.basis, "stamps": h.stamps}
	}
	var a deltaAnswer
	if err := c.call(ctx, http.MethodPost, u, claim, &a); err != nil {
		*h = held{}
		var re *Error
		if errors.As(err, &re) {
			switch re.Status {
			case http.StatusNotFound, http.StatusMethodNotAllowed:
				return nil, errNoRoute
			case http.StatusRequestEntityTooLarge:
				return nil, errTooBig
			}
		}
		return nil, err
	}
	stamps := a.Stamps
	if a.Delta && h.values != nil {
		values := make(map[string]string, len(h.values.Values)+len(a.Values.Values))
		stamps = make(map[string]string, len(h.stamps)+len(a.Stamps))
		for k, v := range h.values.Values {
			values[k] = v
		}
		for k, s := range h.stamps {
			stamps[k] = s
		}
		for _, k := range a.Removed {
			delete(values, k)
			delete(stamps, k)
		}
		for k, v := range a.Values.Values {
			values[k] = v
		}
		for k, s := range a.Stamps {
			stamps[k] = s
		}
		a.Values.Values = values
	}
	v := a.Values
	v.Digest = a.Digest
	*h = held{values: &v, digest: a.Digest, basis: a.Basis, stamps: stamps}
	return &v, nil
}

// deltaValues is freshValues through the delta route, keeping the answer in h. Any failure of the
// delta reads in full (a rolld without the route: from then on).
func (c *Client) deltaValues(ctx context.Context, env, path string, h *held) (*Values, error) {
	if !h.off && !c.noDelta.Load() {
		e, err := c.env(ctx, env)
		if err != nil {
			return nil, err
		}
		v, err := c.readDelta(ctx, e+"/values/delta"+query(path), h)
		if err == nil {
			// The newest answer: a kept one for the folder goes.
			c.cacheMu.Lock()
			delete(c.cache, e+"/values"+query(path))
			c.cacheMu.Unlock()
			return v.clone(), nil
		}
		if ctx.Err() != nil {
			return nil, err
		}
		switch {
		case errors.Is(err, errNoRoute):
			c.noDelta.Store(true)
		case errors.Is(err, errTooBig):
			h.off = true
		}
	}
	return c.freshValues(ctx, env, path)
}

// clone is a copy the caller may change without changing what CacheTTL keeps.
func (v *Values) clone() *Values {
	out := *v
	out.Values = make(map[string]string, len(v.Values))
	for k, x := range v.Values {
		out.Values[k] = x
	}
	out.Problems = append([]Problem(nil), v.Problems...)
	out.Leases = append([]string(nil), v.Leases...)
	if v.LeaseEnds != nil {
		out.LeaseEnds = make(map[string]int64, len(v.LeaseEnds))
		for k, x := range v.LeaseEnds {
			out.LeaseEnds[k] = x
		}
	}
	out.Dynamic = append([]string(nil), v.Dynamic...)
	out.Linked = append([]string(nil), v.Linked...)
	out.Followed = append([]Followed(nil), v.Followed...)
	out.Links = append([]Link(nil), v.Links...)
	out.Plain = append([]string(nil), v.Plain...)
	out.Withheld = append([]string(nil), v.Withheld...)
	out.Sensitive = append([]string(nil), v.Sensitive...)
	return &out
}

// cachedValues answers from memory within CacheTTL, else asks for what changed since the kept
// answer (`…/values/delta`; the full set when nothing is kept). Where that fails, a conditional
// read: a 304 keeps the values. e is the environment's route, q the query; noDynamic: read with
// `dynamic=false`, so naming dynamic keys holds no credential; unresolved: `resolve=false`, which
// the delta route doesn't take (it always resolves), so only conditional reads.
func (c *Client) cachedValues(ctx context.Context, e, q string, noDynamic, unresolved bool) (*Values, error) {
	now := time.Now
	if c.Now != nil {
		now = c.Now
	}
	key := e + "/values" + q
	c.cacheMu.Lock()
	hit, ok := c.cache[key]
	c.cacheMu.Unlock()
	if ok && now().Sub(hit.at) < c.CacheTTL {
		return hit.values, nil
	}
	off := hit.off
	if !off && !unresolved && !c.noDelta.Load() {
		h := hit.held
		v, err := c.readDelta(ctx, e+"/values/delta"+q, &h)
		if err == nil {
			c.keep(key, cached{held: h, at: now()}, noDynamic)
			return v, nil
		}
		if ctx.Err() != nil {
			return nil, err
		}
		// Any failure reads in full below.
		switch {
		case errors.Is(err, errNoRoute):
			c.noDelta.Store(true)
		case errors.Is(err, errTooBig):
			off = true
		}
	}
	var out *Values
	err := c.authed(ctx, func(token string) (err error) {
		out, err = c.revalidate(ctx, token, key, hit, ok, now, noDynamic, off)
		return err
	})
	return out, err
}

// keep keeps an answer for CacheTTL, unless it holds dynamic credentials (they end with their
// lease; with `dynamic=false` there are none, only their names) or a key that didn't resolve (the
// digest may not move when the link recovers). Past CacheSize, the folder read longest ago goes.
func (c *Client) keep(key string, k cached, noDynamic bool) {
	c.cacheMu.Lock()
	defer c.cacheMu.Unlock()
	if (len(k.values.Dynamic) > 0 && !noDynamic) || len(k.values.Problems) > 0 {
		delete(c.cache, key)
		return
	}
	if c.cache == nil {
		c.cache = map[string]cached{}
	}
	if _, kept := c.cache[key]; !kept && c.CacheSize > 0 && len(c.cache) >= c.CacheSize {
		oldest := ""
		for k, x := range c.cache {
			if oldest == "" || x.at.Before(c.cache[oldest].at) {
				oldest = k
			}
		}
		delete(c.cache, oldest)
	}
	c.cache[key] = k
}

// revalidate is one conditional read of path with token: a 304 keeps hit's values. off: the
// folder's claims are past what rolld takes, kept with the answer.
func (c *Client) revalidate(ctx context.Context, token, path string, hit cached, ok bool, now func() time.Time, noDynamic, off bool) (*Values, error) {
	sep := "?"
	if strings.Contains(path, "?") {
		sep = "&"
	}
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, strings.TrimRight(c.API, "/")+path+sep+"digest=1", nil)
	if err != nil {
		return nil, err
	}
	if token != "" {
		req.Header.Set("Authorization", "Bearer "+token)
	}
	if ok && hit.digest != "" {
		req.Header.Set("If-None-Match", `"`+hit.digest+`"`)
	}
	res, err := c.do(req)
	if err != nil {
		return nil, err
	}
	defer res.Body.Close()
	if res.StatusCode == http.StatusNotModified && ok {
		hit.at, hit.off = now(), off
		c.keep(path, hit, noDynamic)
		return hit.values, nil
	}
	data, rerr := readAnswer(res.Body)
	if rerr != nil {
		return nil, rerr
	}
	if res.StatusCode >= 300 {
		return nil, failure(res, data)
	}
	var v Values
	if json.Unmarshal(data, &v) != nil {
		return nil, notJSON()
	}
	etag := strings.Trim(strings.TrimPrefix(res.Header.Get("ETag"), "W/"), `"`)
	if v.Digest == "" {
		v.Digest = etag
	}
	c.keep(path, cached{held: held{values: &v, digest: etag, off: off}, at: now()}, noDynamic)
	return &v, nil
}

// Resolve is env's values as consumer (`app:web`), what a running service gets: dynamic
// credentials' leases are the consumer's, and the read is the consumer's in the audit log.
func (c *Client) Resolve(ctx context.Context, env, path, consumer string) (*Values, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return nil, err
	}
	var v Values
	return &v, c.call(ctx, http.MethodPost, e+"/resolve", map[string]any{"consumer": consumer, "path": orRoot(path)}, &v)
}

// ResolveSealed is Resolve with the values sealed to key on the server and opened here: they are
// never in the clear between the two. They open only as the project, env, folder and consumer asked
// for (an *Error with the code sealed_context for a box sealed for anything else).
func (c *Client) ResolveSealed(ctx context.Context, env, path, consumer string, key *ecdh.PrivateKey) (*Values, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return nil, err
	}
	var s struct {
		Sealed    Sealed           `json:"sealed"`
		Context   string           `json:"context"`
		Problems  []Problem        `json:"problems"`
		Leases    []string         `json:"leases"`
		LeaseEnds map[string]int64 `json:"lease_ends"`
		Dynamic   []string         `json:"dynamic"`
		Linked    []string         `json:"linked"`
		Followed  []Followed       `json:"followed"`
	}
	if err := c.call(ctx, http.MethodPost, e+"/resolve", map[string]any{"consumer": consumer, "path": orRoot(path), "seal_to": PublicKey(key), "seal_version": 2}, &s); err != nil {
		return nil, err
	}
	// Opened only as what was asked: the context the answer carries isn't trusted.
	p, err := c.ProjectID(ctx)
	if err != nil {
		return nil, err
	}
	want := sealContext(p, env, path, consumer)
	if s.Context != want {
		return nil, &Error{Status: http.StatusBadGateway, Code: "sealed_context", Message: fmt.Sprintf("the sealed values are for %s, not %s", s.Context, want)}
	}
	plain, err := Open(s.Sealed, key, want)
	if err != nil {
		return nil, &Error{Status: http.StatusBadGateway, Code: "sealed_context", Message: "the sealed values don't open as " + want}
	}
	v := Values{Problems: s.Problems, Leases: s.Leases, LeaseEnds: s.LeaseEnds, Dynamic: s.Dynamic, Linked: s.Linked, Followed: s.Followed}
	if err := json.Unmarshal(plain, &v.Values); err != nil {
		return nil, &Error{Status: http.StatusBadGateway, Message: "the sealed values aren't a map"}
	}
	return &v, nil
}

// Digest moves whenever env's values under path would; it reads no value.
func (c *Client) Digest(ctx context.Context, env, path string) (string, error) {
	return c.DigestSince(ctx, env, path, "", 0)
}

// DigestSince long-polls the digest: it answers as soon as it differs from since, or with the same
// one once wait (at most 25 s, the server's limit) runs out. A server without long polls answers at once.
func (c *Client) DigestSince(ctx context.Context, env, path, since string, wait time.Duration) (string, error) {
	e, err := c.env(ctx, env)
	if err != nil {
		return "", err
	}
	q := query(path)
	// Under the client's own timeout, and the server's 25 s.
	if c.HTTP != nil && c.HTTP.Timeout > 0 {
		wait = min(wait, c.HTTP.Timeout-5*time.Second)
	}
	if since != "" && wait >= time.Second {
		sep := "?"
		if q != "" {
			sep = "&"
		}
		q += sep + "since=" + url.QueryEscape(since) + "&wait=" + strconv.Itoa(int(min(wait, 25*time.Second)/time.Second))
	}
	var d struct {
		Digest string `json:"digest"`
	}
	return d.Digest, c.call(ctx, http.MethodGet, e+"/digest"+q, nil, &d)
}

// Renew pushes a dynamic lease's expiry out by ttlMinutes (0: its link's TTL).
func (c *Client) Renew(ctx context.Context, lease string, ttlMinutes int) (*Lease, error) {
	p, err := c.ProjectID(ctx)
	if err != nil {
		return nil, err
	}
	body := map[string]any{}
	if ttlMinutes > 0 {
		body["ttl_minutes"] = ttlMinutes
	}
	var l Lease
	return &l, c.call(ctx, http.MethodPost, "/v1/secrets/projects/"+url.PathEscape(p)+"/leases/"+url.PathEscape(lease)+"/renew", body, &l)
}

// Revoke ends a dynamic lease now (`DELETE …/leases/{id}`): its credential stops working, for a
// consumer that's done with it before its TTL.
func (c *Client) Revoke(ctx context.Context, lease string) error {
	p, err := c.ProjectID(ctx)
	if err != nil {
		return err
	}
	return c.call(ctx, http.MethodDelete, "/v1/secrets/projects/"+url.PathEscape(p)+"/leases/"+url.PathEscape(lease), nil, nil)
}

// Watch is what Client.Watch follows and how often.
type Watch struct {
	Path string
	// Consumer, when set, resolves as it (Resolve) instead of reading (Values). `…/resolve` has no
	// delta reads, so each change resolves the whole folder.
	Consumer string
	// Every is how often the digest is checked (default 5 s).
	Every time.Duration
	// RenewEvery is how often a lease whose end the answer doesn't say (a server before
	// `lease_ends`) is renewed (default 10 minutes), until a renewal says when it ends. A lease
	// whose end is known is renewed at two thirds of the life it has left, as `roll run --watch`
	// renews.
	RenewEvery time.Duration
	// RevokeOnStop revokes the watch's dynamic credentials' leases when it no longer hands them
	// out: the ones a change replaced once OnChange has taken the new values, and the current ones
	// when ctx ends (before Watch returns). Off by default: a lease then ends with its TTL.
	RevokeOnStop bool
	// OnChange gets the values at the start and again each time they change. Values that don't
	// resolve never reach it: what's running keeps the previous ones, and they're read again after
	// a backoff, as a read that failed is, until they resolve (the digest may not move when a link
	// recovers).
	OnChange func(*Values) error
	// OnError gets a check, a fetch or a renewal that failed; the watch goes on.
	OnError func(error)
}

// watchBackoff is how long a watch waits after a round that failed (failures in a row), as
// @roll/secrets does: 1 s doubling with each failure, with jitter, never past every; at least a
// 429's Retry-After (at most an hour); and a refused token (401, 403) all of every, since asking
// again soon won't change it.
func watchBackoff(err error, failures int, every time.Duration) time.Duration {
	d := min(every, time.Second<<min(failures-1, 20))
	backoff := d/2 + rand.N(d/2+1)
	var e *Error
	if !errors.As(err, &e) {
		return backoff
	}
	if e.Status == http.StatusUnauthorized || e.Status == http.StatusForbidden {
		return every
	}
	if e.Status == http.StatusTooManyRequests && e.RetryAfter > 0 {
		return max(min(e.RetryAfter, time.Hour), backoff)
	}
	return backoff
}

// Watch calls w.OnChange with env's values now, then again whenever its digest moves, renewing
// the dynamic leases of the latest values meanwhile (as `roll run --watch` does: each at two
// thirds of the life it has left, a failed renewal tried again with a backoff well before the
// lease ends), until ctx ends. A read that fails goes to w.OnError and is tried again after a wait
// (watchBackoff); the watch never stops by itself.
func (c *Client) Watch(ctx context.Context, env string, w Watch) error {
	every, renewEvery := w.Every, w.RenewEvery
	if every <= 0 {
		every = 5 * time.Second
	}
	if renewEvery <= 0 {
		renewEvery = 10 * time.Minute
	}
	fail := w.OnError
	if fail == nil {
		fail = func(error) {}
	}
	var last string
	var h held
	// The latest values' leases, each with when it's next renewed; and those handed to OnChange
	// and not revoked (RevokeOnStop).
	type renewal struct {
		end      int64
		at       time.Time
		failures int
	}
	due := map[string]*renewal{}
	handed := map[string]bool{}
	// A lease that can't be renewed: the next tick reads again for a new credential, whatever the
	// digest says.
	reread := false
	nowMs := func() int64 { return time.Now().UnixMilli() }
	// Rounds that failed in a row: the wait after one grows with them (watchBackoff).
	failures := 0
	failed := func(err error) time.Duration {
		failures++
		fail(err)
		return watchBackoff(err, failures, every)
	}
	// tick reads the digest, and the values when it moved, and says when to ask again: at once
	// after a held long poll or a change, after every when the server answered at once (no long
	// polls), and after a backoff when a read failed (the digest still differs, so asking at once
	// would loop).
	tick := func() time.Duration {
		// A long poll: a change arrives within a second or two.
		asked := time.Now()
		wait := 25 * time.Second
		if reread {
			wait = 0
		}
		now, err := c.DigestSince(ctx, env, w.Path, last, wait)
		if err != nil {
			return failed(err)
		}
		again := every
		if last != "" && (now != last || time.Since(asked) >= time.Second) {
			again = 0
		}
		if now == last && !reread {
			failures = 0
			return again
		}
		var v *Values
		if w.Consumer != "" {
			v, err = c.Resolve(ctx, env, w.Path, w.Consumer)
		} else {
			v, err = c.deltaValues(ctx, env, w.Path, &h)
		}
		if err != nil {
			return failed(err) // the next tick tries again
		}
		if len(v.Problems) > 0 {
			// A read that failed: last stays where it was, so the next tick reads again after the
			// backoff, whether or not the digest moves again.
			return failed(&Error{Status: 409, Code: "unresolved", Message: fmt.Sprintf("%s doesn't resolve: %s: %s", env, v.Problems[0].Key, v.Problems[0].Problem)})
		}
		failures = 0
		reread = false
		before := last
		last = now
		kept := due
		due = make(map[string]*renewal, len(v.Leases))
		for _, id := range v.Leases {
			if r, ok := kept[id]; ok {
				due[id] = r
			} else if wait, ok := renewIn(v.LeaseEnds[id], nowMs(), renewEvery.Milliseconds()); ok {
				due[id] = &renewal{end: v.LeaseEnds[id], at: time.Now().Add(time.Duration(wait) * time.Millisecond)}
			}
			if w.RevokeOnStop {
				handed[id] = true
			}
		}
		if err := w.OnChange(v); err != nil {
			if before == "" {
				last = ""
			}
			fail(err)
		} else if w.RevokeOnStop {
			// Taken: the leases it replaced are no longer in use.
			for id := range handed {
				if !slices.Contains(v.Leases, id) {
					if err := c.Revoke(ctx, id); err != nil {
						fail(err)
					}
					delete(handed, id)
				}
			}
		}
		return again
	}
	// renewDue renews each lease that's due and schedules it again from what the answer says.
	renewDue := func() {
		for id, r := range due {
			if r.at.After(time.Now()) {
				continue
			}
			l, err := c.Renew(ctx, id, 0)
			if err == nil {
				if l.ExpiresAt > 0 {
					r.end = l.ExpiresAt
				}
				r.failures = 0
				if wait, ok := renewIn(r.end, nowMs(), renewEvery.Milliseconds()); ok {
					r.at = time.Now().Add(time.Duration(wait) * time.Millisecond)
				} else {
					delete(due, id)
				}
				continue
			}
			if ctx.Err() != nil {
				return
			}
			fail(err)
			status, after := 0, int64(0)
			var e *Error
			if errors.As(err, &e) {
				status, after = e.Status, min(e.RetryAfter, time.Hour).Milliseconds()
			}
			r.failures++
			if wait, ok := retryIn(r.failures, r.end, nowMs(), after, rand.Float64()); ok && retryable(status) {
				r.at = time.Now().Add(time.Duration(wait) * time.Millisecond)
			} else {
				delete(due, id)
				reread = reread || rereads(status)
			}
		}
	}
	// soonest is the wait until the next lease is due, and whether one is.
	soonest := func() (time.Duration, bool) {
		var at time.Time
		for _, r := range due {
			if at.IsZero() || r.at.Before(at) {
				at = r.at
			}
		}
		return max(0, time.Until(at)), !at.IsZero()
	}
	next := time.NewTimer(0)
	renew := time.NewTimer(time.Hour)
	renew.Stop()
	defer next.Stop()
	defer renew.Stop()
	schedule := func() {
		renew.Stop()
		if d, ok := soonest(); ok {
			renew.Reset(d)
		}
	}
	for {
		select {
		case <-ctx.Done():
			if w.RevokeOnStop {
				// The watch's context has ended: its own, for a few seconds at most.
				end, cancel := context.WithTimeout(context.WithoutCancel(ctx), 10*time.Second)
				for id := range handed {
					_ = c.Revoke(end, id)
				}
				cancel()
			}
			return ctx.Err()
		case <-next.C:
			next.Reset(tick())
			schedule()
		case <-renew.C:
			renewDue()
			schedule()
			if reread {
				next.Reset(0)
			}
		}
	}
}
