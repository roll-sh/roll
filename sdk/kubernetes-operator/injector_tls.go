package main

// The injector's TLS, as Vault's injector does it: at start it makes its own CA and a serving
// certificate for its Service (kept in memory only), and writes the CA into its own
// MutatingWebhookConfiguration's caBundle: that one object, by name (its RBAC names nothing else),
// and only the webhooks in it that call its Service. It checks again every 30 s, so an upgrade that
// put the chart's empty caBundle back is mended within one. With cert-manager instead
// (ROLL_INJECTOR_TLS_DIR), it serves the mounted certificate, reloaded when it changes, and leaves
// the caBundle to cert-manager's CA injector.

import (
	"context"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/pem"
	"errors"
	"fmt"
	"log"
	"math/big"
	"net/http"
	"net/url"
	"os"
	"os/signal"
	"path/filepath"
	"strings"
	"sync"
	"syscall"
	"time"
)

// selfSigned is a CA and a serving certificate for service.namespace, valid for a year (made anew at
// every start). caPEM is what goes in the caBundle.
func selfSigned(service, namespace string, now time.Time) (tls.Certificate, []byte, error) {
	caKey, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return tls.Certificate{}, nil, err
	}
	serial := func() *big.Int {
		n, _ := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 127))
		return n
	}
	ca := &x509.Certificate{
		SerialNumber:          serial(),
		Subject:               pkix.Name{CommonName: "roll secrets injector CA"},
		NotBefore:             now.Add(-time.Hour),
		NotAfter:              now.Add(365 * 24 * time.Hour),
		IsCA:                  true,
		BasicConstraintsValid: true,
		MaxPathLenZero:        true,
		KeyUsage:              x509.KeyUsageCertSign,
	}
	caDER, err := x509.CreateCertificate(rand.Reader, ca, ca, &caKey.PublicKey, caKey)
	if err != nil {
		return tls.Certificate{}, nil, err
	}
	ca, _ = x509.ParseCertificate(caDER)
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		return tls.Certificate{}, nil, err
	}
	host := service + "." + namespace + ".svc"
	leaf := &x509.Certificate{
		SerialNumber: serial(),
		Subject:      pkix.Name{CommonName: host},
		DNSNames:     []string{service, service + "." + namespace, host, host + ".cluster.local"},
		NotBefore:    now.Add(-time.Hour),
		NotAfter:     now.Add(365 * 24 * time.Hour),
		KeyUsage:     x509.KeyUsageDigitalSignature,
		ExtKeyUsage:  []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth},
	}
	der, err := x509.CreateCertificate(rand.Reader, leaf, ca, &key.PublicKey, caKey)
	if err != nil {
		return tls.Certificate{}, nil, err
	}
	cert := tls.Certificate{Certificate: [][]byte{der}, PrivateKey: key}
	return cert, pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: caDER}), nil
}

// mutatingWebhookConfiguration, as far as the caBundle needs it.
type mutatingWebhookConfiguration struct {
	Webhooks []struct {
		Name         string `json:"name"`
		ClientConfig struct {
			CABundle string `json:"caBundle"`
			Service  *struct {
				Name      string `json:"name"`
				Namespace string `json:"namespace"`
			} `json:"service"`
		} `json:"clientConfig"`
	} `json:"webhooks"`
}

// patchCABundle writes caPEM into the caBundle of each webhook of the configuration `name` that
// calls service.namespace, when it isn't there already. Each replace is guarded by a test of the
// webhook's name, so a configuration reordered meanwhile fails the patch instead of changing
// another webhook. It reads and patches that object only.
func patchCABundle(ctx context.Context, k *kube, name, service, namespace string, caPEM []byte) (bool, error) {
	path := "/apis/admissionregistration.k8s.io/v1/mutatingwebhookconfigurations/" + url.PathEscape(name)
	var cfg mutatingWebhookConfiguration
	if err := k.call(ctx, http.MethodGet, path, "", nil, &cfg); err != nil {
		return false, err
	}
	want := base64.StdEncoding.EncodeToString(caPEM)
	var ops []patchOp
	ours := 0
	for i, w := range cfg.Webhooks {
		s := w.ClientConfig.Service
		if s == nil || s.Name != service || s.Namespace != namespace {
			continue
		}
		ours++
		if w.ClientConfig.CABundle == want {
			continue
		}
		at := fmt.Sprintf("/webhooks/%d", i)
		ops = append(ops, patchOp{"test", at + "/name", w.Name}, patchOp{"add", at + "/clientConfig/caBundle", want})
	}
	if ours == 0 {
		return false, fmt.Errorf("no webhook in %s calls the Service %s/%s", name, namespace, service)
	}
	if len(ops) == 0 {
		return false, nil
	}
	return true, k.call(ctx, http.MethodPatch, path, "application/json-patch+json", ops, nil)
}

// keepCABundle patches the caBundle now and every `every` after, until ctx ends.
func keepCABundle(ctx context.Context, k *kube, name, service, namespace string, caPEM []byte, every time.Duration) {
	for {
		changed, err := patchCABundle(ctx, k, name, service, namespace, caPEM)
		switch {
		case err != nil:
			log.Printf("writing the CA into %s: %v", name, err)
		case changed:
			log.Printf("wrote this start's CA into %s", name)
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(every):
		}
	}
}

// dirCert serves tls.crt and tls.key from a directory (cert-manager's Secret, mounted), read again
// when either file changes.
type dirCert struct {
	dir  string
	mu   sync.Mutex
	at   time.Time
	cert *tls.Certificate
}

func (d *dirCert) get(*tls.ClientHelloInfo) (*tls.Certificate, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	crt, key := filepath.Join(d.dir, "tls.crt"), filepath.Join(d.dir, "tls.key")
	var newest time.Time
	for _, f := range []string{crt, key} {
		st, err := os.Stat(f)
		if err != nil {
			if d.cert != nil {
				return d.cert, nil
			}
			return nil, err
		}
		if st.ModTime().After(newest) {
			newest = st.ModTime()
		}
	}
	if d.cert == nil || newest.After(d.at) {
		c, err := tls.LoadX509KeyPair(crt, key)
		if err != nil {
			if d.cert != nil {
				return d.cert, nil
			}
			return nil, err
		}
		d.cert, d.at = &c, newest
	}
	return d.cert, nil
}

// injectMain is `operator inject`.
func injectMain() {
	env := func(k string) string { return strings.TrimSpace(os.Getenv(k)) }
	cfg := injectorConfig{
		apiURL:    env("ROLL_API_URL"),
		audience:  env("ROLL_INJECTOR_AUDIENCE"),
		image:     env("ROLL_INJECTOR_IMAGE"),
		resources: map[string]string{},
	}
	if cfg.apiURL == "" {
		log.Fatal("ROLL_API_URL isn't set: the sidecars' roll API")
	}
	if cfg.audience == "" {
		cfg.audience = cfg.apiURL
	}
	if cfg.image == "" {
		log.Fatal("ROLL_INJECTOR_IMAGE isn't set: the agent's image (one whose entrypoint is roll)")
	}
	for _, name := range []string{"cpu-request", "cpu-limit", "memory-request", "memory-limit"} {
		v := env("ROLL_INJECTOR_" + strings.ToUpper(strings.ReplaceAll(name, "-", "_")))
		if v == "" {
			continue
		}
		if !quantityRe.MatchString(v) {
			log.Fatalf("ROLL_INJECTOR_%s: a Kubernetes quantity (got %q)", strings.ToUpper(strings.ReplaceAll(name, "-", "_")), v)
		}
		cfg.resources[name] = v
	}
	addr := env("ROLL_INJECTOR_ADDR")
	if addr == "" {
		addr = ":8443"
	}
	k, err := kubeFromEnv()
	if err != nil {
		log.Fatal(err)
	}
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGTERM, os.Interrupt)
	defer stop()

	tlsCfg := &tls.Config{MinVersion: tls.VersionTLS12}
	if dir := env("ROLL_INJECTOR_TLS_DIR"); dir != "" {
		d := &dirCert{dir: dir}
		if _, err := d.get(nil); err != nil {
			log.Fatalf("ROLL_INJECTOR_TLS_DIR: %v", err)
		}
		tlsCfg.GetCertificate = d.get
	} else {
		webhook, service, namespace := env("ROLL_INJECTOR_WEBHOOK"), env("ROLL_INJECTOR_SERVICE"), env("ROLL_INJECTOR_NAMESPACE")
		if webhook == "" || service == "" || namespace == "" {
			log.Fatal("set ROLL_INJECTOR_WEBHOOK, ROLL_INJECTOR_SERVICE and ROLL_INJECTOR_NAMESPACE (its MutatingWebhookConfiguration and Service), or ROLL_INJECTOR_TLS_DIR (cert-manager)")
		}
		cert, caPEM, err := selfSigned(service, namespace, time.Now())
		if err != nil {
			log.Fatal(err)
		}
		tlsCfg.Certificates = []tls.Certificate{cert}
		go keepCABundle(ctx, k, webhook, service, namespace, caPEM, 30*time.Second)
	}
	srv := &http.Server{
		Addr:              addr,
		Handler:           &injector{cfg: cfg, ready: nativeSidecars(k)},
		TLSConfig:         tlsCfg,
		ReadHeaderTimeout: 10 * time.Second,
		ReadTimeout:       30 * time.Second,
		WriteTimeout:      30 * time.Second,
	}
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), 10*time.Second)
		defer cancel()
		_ = srv.Shutdown(shutdown)
	}()
	log.Printf("roll secrets injector: listening on %s; sidecars use %s and log in to %s", addr, cfg.image, cfg.apiURL)
	if err := srv.ListenAndServeTLS("", ""); err != nil && !errors.Is(err, http.ErrServerClosed) {
		log.Fatal(err)
	}
}
