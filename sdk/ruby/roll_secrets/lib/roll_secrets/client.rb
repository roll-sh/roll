# frozen_string_literal: true

require "json"
require "net/http"
require "ipaddr"
require "openssl"
require "uri"

module RollSecrets
  # Reads one project's secrets, and writes one key at a time.
  #
  # Who the token is decides what it reads: a roll token (+rlt_…+, roll-access's) with a rule on
  # the project, a workload identity's login (+login_with_identity+, +from_env+), the operator
  # token, or a person's own sign-in (a connection they signed in themselves, +roll login+'s
  # +rlo_…+). Only that last one reads the person's personal overrides in +values+; +set+ and
  # +delete+ act on the shared value.
  class Client
    ANSWER_LIMIT = 16 << 20
    ERROR_LIMIT = 1 << 16
    # The longest a digest's long poll is held (the server's limit).
    LONG_POLL = 25

    attr_reader :api, :timeout, :cache_ttl, :cache_size, :insecure_http
    attr_accessor :token, :project
    # Renews the token of a client a workload identity's login made.
    attr_accessor :relogin # :nodoc:

    # +cache_ttl+ (seconds) keeps +values+ answers that long and answers from memory meanwhile;
    # after that it asks again with the answer's digest and every key's stamp (+…/values/delta+): an
    # unchanged folder costs what a 304 does, and a changed one only its changed keys. A folder
    # holding dynamic credentials is never kept (they end with their lease), unless it was read
    # with +dynamic: false+. +cache_size+ caps how many folders are kept: past it, the one read
    # longest ago goes (0: no cap). +clock+ is for tests. +retries+: how many times a read (a GET) is
    # tried again when roll didn't answer or answered 5xx, after 0.25 s and then 0.5 s (with
    # jitter), as every roll client does; never a write, and never a 4xx. +insecure_http+ lets +api+
    # be plain +http://+ on another machine, the token in the clear (a network you trust; default:
    # ROLL_INSECURE_HTTP=1); without it only +https://+ or loopback, else SecretsError (400, +config+).
    def initialize(api, token, project: nil, timeout: 30.0, cache_ttl: 0.0, cache_size: 0, clock: -> { Process.clock_gettime(Process::CLOCK_MONOTONIC) }, retries: 2, insecure_http: nil)
      @insecure_http = insecure_http.nil? ? %w[1 true yes].include?(ENV["ROLL_INSECURE_HTTP"].to_s.strip.downcase) : insecure_http
      if !@insecure_http && Client.plain_http_elsewhere?(api.to_s)
        raise SecretsError.new("#{api} is plain http:// to another machine: the token would cross the network in the clear. Use https://, or insecure_http: true (ROLL_INSECURE_HTTP=1) on a network you trust", 400, "config")
      end
      @api = api.to_s.sub(%r{/+\z}, "")
      @token = token
      @project = project
      @timeout = timeout
      @retries = [retries.to_i, 0].max
      @cache_ttl = cache_ttl
      @cache_size = cache_size
      @clock = clock
      @cache = {}
      @cache_lock = Mutex.new
      # A rolld without +…/values/delta+: reads are full (conditional, with cache_ttl).
      @no_delta = false
      @project_lock = Mutex.new
      @relogin = nil
      # One kept connection per thread (see session).
      @sessions = {}
      @sessions_lock = Mutex.new
      # Read-your-writes across regions (docs/secrets/multi-region.md, 4.8): the newest +X-Roll-Seq+
      # an answer carried, sent back as +X-Roll-Min-Seq+, so a read region never answers older than
      # what this client wrote or read.
      @seq = 0
      @seq_lock = Mutex.new
    end

    # Names the API and the project, never the token.
    def inspect
      "#<#{self.class.name} api=#{@api.inspect} project=#{@project.inspect}>"
    end
    alias to_s inspect

    # The project: as given, or the token's own (GET /v1/secrets/whoami).
    def project_id
      @project_lock.synchronize do
        unless @project && !@project.empty?
          who = call("GET", "/v1/secrets/whoami") || {}
          raise SecretsError.new("this token isn't limited to one project: pass project", 400, "project") if who["project"].to_s.empty?
          @project = who["project"]
        end
        @project
      end
    end

    # +env+'s values under +path+ (the root by default), references resolved (+resolve: false+:
    # as written). +fresh+ skips +cache_ttl+ (a watch that saw the digest move reads anew).
    # +dynamic: false+ issues no dynamic credential (for a reader that can't renew a lease): those
    # keys are left out and named in Values#dynamic, and such an answer can be kept.
    def values(env, path: "", fresh: false, dynamic: true, resolve: true)
      e = env_path(env)
      q = query(path: path, resolve: resolve ? nil : "false", dynamic: dynamic ? nil : "false")
      url = e + "/values" + q
      if @cache_ttl <= 0 || fresh
        v = Values.of(call("GET", url))
        @cache_lock.synchronize { @cache.delete(url) } if fresh
        return v
      end
      Marshal.load(Marshal.dump(cached(e, q, keep_dynamic: !dynamic, delta: resolve)))
    end

    # +env+'s values under +path+ as text in +format+: +dotenv+, +shell+, +json+, +yaml+, +docker+
    # (an +--env-file+) or +kubernetes+ (a Secret). +dynamic+ and +resolve+ as for +values+.
    # +cache_ttl+ never keeps it.
    def export(env, format, path: "", dynamic: true, resolve: true)
      call("GET", env_path(env) + "/values" + query(path: path, format: format, resolve: resolve ? nil : "false", dynamic: dynamic ? nil : "false"), raw: true)
    end

    # +key+'s record (a SecretInfo) as +path+'s folder (the root by default) sees it, without its
    # value: its version, comment, link kind and where it's set (+source+: its own, a base's or an
    # import's). nil when the folder has no such key.
    def secret(env, key, path: "")
      SecretInfo.of(call("GET", secret_path(env, key, path)) || {})
    rescue SecretsError => e
      raise unless e.status == 404
      nil
    end

    # +key+'s value as stored, references left as written (+resolve=false+). A reveal: the token
    # needs +reveal+, the read is audited, and +cache_ttl+ never keeps it. A linked key's value
    # still comes from its link. A key that doesn't read (sensitive, a link that failed) is a
    # SecretsError with the code +unresolved+; errors never hold the value.
    def stored_value(env, key, path: "")
      r = call("GET", secret_path(env, key, path, "/value", resolve: "false")) || {}
      problem = (r["problems"] || []).first
      raise SecretsError.new("#{key} doesn't read: #{problem["problem"]}", 409, "unresolved") if problem
      raise SecretsError.new("the answer for #{key} has no value", 502) unless r["value"].is_a?(String)
      r["value"]
    end

    # Sets +key+ to +value+ in +path+'s folder (the root by default), replacing a link the key had;
    # +comment+ and the change's +message+ are optional. Answers a Written: the change (nil when the
    # same value again writes nothing) and the key's new record. A protected environment, or a
    # folder that needs approval, is a SecretsError with the code +approval_required+ (open a change
    # request instead). Errors never hold the value. Drops the cached reads.
    def set(env, key, value, path: "", comment: nil, message: nil)
      body = { "value" => value, "link" => nil }
      body["comment"] = comment unless comment.nil?
      body["message"] = message unless message.nil?
      w = call("PUT", secret_path(env, key, path), body) || {}
      Written.new(Change.of(w["change"]), w["secret"], (w["warnings"] || []).to_a)
    ensure
      drop_cache
    end

    # Deletes +key+ from +path+'s folder. A key that isn't there (or only shows through a base or an
    # import) is +deleted: false+, not an error; +approval_required+ as for +set+. Drops the cached
    # reads.
    def delete(env, key, path: "")
      w = call("DELETE", secret_path(env, key, path)) || {}
      Deleted.new(true, Change.of(w["change"]))
    rescue SecretsError => e
      raise unless e.status == 404
      Deleted.new(false, nil)
    ensure
      drop_cache
    end

    # The current one-time code of +env+'s TOTP key +key+ (docs/secrets.md, "TOTP keys"), a Totp. It
    # needs reveal, as reading the seed does, and is audited without the code.
    def totp(env, key, path: "")
      d = call("GET", secret_path(env, key, path, "/totp"))
      Totp.new(d["code"], d["expires_at"], d["period"])
    end

    # +env+'s values as +consumer+ (+app:web+), what a running service gets: dynamic credentials'
    # leases are the consumer's, and the read is the consumer's in the audit log.
    def resolve(env, consumer, path: "")
      Values.of(call("POST", env_path(env) + "/resolve", { "consumer" => consumer, "path" => or_root(path) }))
    end

    # +resolve+ with the values sealed to +key+ (RollSecrets.generate_key) on the server and opened
    # here: they are never in the clear between the two. They open only as the project, +env+,
    # +path+ and +consumer+ asked for (a SecretsError with the code +sealed_context+ for a box sealed for
    # anything else).
    def resolve_sealed(env, consumer, key, path: "")
      r = call("POST", env_path(env) + "/resolve", { "consumer" => consumer, "path" => or_root(path), "seal_to" => RollSecrets.public_key(key), "seal_version" => 2 })
      # Opened only as what was asked: the context the answer carries isn't trusted.
      want = RollSecrets.seal_context(project_id, env, path, consumer)
      raise SecretsError.new("the sealed values are for #{r["context"]}, not #{want}", 502, "sealed_context") unless r["context"] == want
      plain = begin
        RollSecrets.open_sealed(r["sealed"], key, want)
      rescue ArgumentError
        raise SecretsError.new("the sealed values don't open as #{want}", 502, "sealed_context")
      end
      opened = begin
        JSON.parse(plain)
      rescue JSON::ParserError
        nil # its message quotes the text: an opened value
      end
      raise SecretsError.new("the sealed values aren't a map", 502) unless opened.is_a?(Hash)
      Values.of(r, opened)
    end

    # Moves whenever +env+'s values under +path+ would; reads no value. With +since+ (a digest the
    # caller has) and +wait+ of at least a second (at most 25), a long poll: it answers as soon as
    # the digest differs from +since+, or with the same one when +wait+ runs out. The request's
    # timeout grows by the wait.
    def digest(env, path: "", since: nil, wait: 0)
      held = since.to_s.empty? || wait < 1 ? 0 : wait.round.clamp(1, LONG_POLL)
      q = held.zero? ? query(path: path) : query(path: path, since: since, wait: held.to_s)
      call("GET", env_path(env) + "/digest" + q, wait: held)["digest"]
    end

    # The project's encryption key +name+ (docs/secrets.md, "Encryption keys"): data is encrypted,
    # signed and HMACed by roll, and the key never leaves it.
    def transit(name)
      Transit.new(self, name)
    end

    # Pushes a dynamic lease's expiry out by +ttl_minutes+ (its link's TTL by default).
    def renew(lease, ttl_minutes: nil)
      body = ttl_minutes ? { "ttl_minutes" => ttl_minutes } : {}
      call("POST", "/v1/secrets/projects/#{esc(project_id)}/leases/#{esc(lease)}/renew", body)
    end

    # Ends a dynamic lease now (+DELETE …/leases/{id}+): its credential stops working.
    def revoke(lease)
      call("DELETE", "/v1/secrets/projects/#{esc(project_id)}/leases/#{esc(lease)}")
      nil
    end

    # Yields the values now, then again whenever they change, renewing the latest values' dynamic
    # leases meanwhile (as +roll run --watch+ does: each at two thirds of the life it has left, a
    # failed renewal tried again with a backoff well before the lease ends; every +renew_every+
    # seconds for a lease whose end the answer doesn't say, a server before +lease_ends+), until
    # +stop+ (a RollSecrets::Stop) is set. With +revoke_on_stop+, the leases a change replaced are
    # revoked once the block has taken the new values, and the current ones when +stop+ is set,
    # before +watch+ returns (otherwise each ends with its TTL). It long-polls the digest, so a change arrives within a second or
    # two; a server that answers at once is asked again every +every+ seconds. Values that don't
    # resolve never reach the block: what's running keeps the previous ones, and they're read again
    # after a backoff until they resolve. Errors go to
    # +on_error+ and the watch goes on; a read that failed is tried again after a wait
    # (Client.watch_backoff), and the watch never stops by itself.
    def watch(env, path: "", consumer: nil, every: 5.0, renew_every: 600.0, on_error: nil, stop: nil, revoke_on_stop: false, &on_change)
      raise ArgumentError, "watch takes a block" unless on_change
      stop ||= Stop.new
      fail_with = on_error || ->(_e) {}
      last = nil
      # The latest values' leases: each one's end (ms), when it's next renewed (monotonic s) and
      # failures in a row. And those handed to the block and not revoked (+revoke_on_stop+).
      due = {}
      handed = []
      every_ms = (renew_every * 1000).to_i
      now_ms = -> { (Time.now.to_f * 1000).to_i }
      # The digest moved, so a kept answer is the old one: only what changed since the values this
      # watch holds (+…/resolve+ has no delta route, so a consumer resolves the folder).
      answer = Held.empty
      failures = 0 # rounds that failed in a row: the wait after one grows with them
      # A lease that can't be renewed: the next round reads again for a new credential, whatever
      # the digest says.
      reread = false
      until stop.set?
        again = false
        pause = every
        begin
          asked = monotonic
          # A long poll never outlasts the next renewal.
          soonest = due.values.map { |d| d[1] }.min
          wait = last && !reread ? ((soonest || (asked + LONG_POLL)) - asked).clamp(1.0, LONG_POLL.to_f) : 0
          v = nil
          begin
            now = digest(env, path: path, since: last, wait: wait)
            break if stop.set? # stopped while the poll was held: nothing more is called back
            if now != last || reread
              v = consumer ? resolve(env, consumer, path: path) : delta_values(env, path, answer)
              # A read that failed: +last+ stays, so it's read again after the backoff, whether or
              # not the digest moves again (it may not when a link recovers), as +roll run --watch+.
              raise SecretsError.new("#{env} doesn't resolve: " + v.problems.map { |p| "#{p.key}: #{p.problem}" }.join("; "), 409, "unresolved") unless v.problems.empty?
            end
          rescue StandardError => e
            # Never at once after a failed read: the digest still differs, so that would loop.
            failures += 1
            pause = Client.watch_backoff(e, failures, every)
            raise
          end
          failures = 0
          # Ask again at once after a poll that was held (a long poll isn't a busy loop) or values
          # that were read.
          again = !last.nil? && monotonic - asked >= 1
          if v
            reread = false
            before = last
            last = now
            # The next poll is a long one, held until the next change.
            again = true
            due = v.leases.each_with_object({}) do |lease, out|
              if due.key?(lease)
                out[lease] = due[lease]
              elsif (first = Leases.renew_in(v.lease_ends[lease], now_ms.call, every_ms))
                out[lease] = [v.lease_ends[lease], monotonic + first / 1000.0, 0]
              end
            end
            handed |= v.leases if revoke_on_stop
            begin
              on_change.call(v)
            rescue StandardError
              if before.nil? # nothing running yet: try again after +every+
                last = nil
                again = false
              end
              raise
            end
            # Taken: the leases it replaced are no longer in use.
            (handed - v.leases).each do |lease|
              handed.delete(lease)
              revoke(lease)
            rescue StandardError => e
              fail_with.call(e)
            end
          end
        rescue StandardError => e # the watch goes on, as documented
          fail_with.call(e)
        end
        # Never past the next renewal.
        soonest = due.values.map { |d| d[1] }.min
        pause = [pause, [soonest - monotonic, 0.0].max].min if soonest
        break if !again && pause.positive? && stop.wait(pause)

        reread = true if !stop.set? && renew_due(due, every_ms, now_ms, fail_with)
      end
      handed.each do |lease|
        revoke(lease)
      rescue StandardError
        nil # stopped: nothing more is called back
      end
      nil
    end

    # Renews each of a watch's leases that's due, and schedules it again from what the answer says
    # (+due+: lease => [end, at, failures]). True when one can't be renewed, for the watch to read
    # again for a new credential. :nodoc:
    def renew_due(due, every_ms, now_ms, fail_with)
      reread = false
      due.keys.each do |lease|
        d = due[lease]
        next if d[1] > monotonic

        begin
          ends = renew(lease)["expires_at"]
          d[0] = ends if ends.is_a?(Integer)
          d[2] = 0
          wait = Leases.renew_in(d[0], now_ms.call, every_ms)
        rescue StandardError => e
          fail_with.call(e)
          d[2] += 1
          status = e.is_a?(SecretsError) ? e.status : 0
          after = e.is_a?(SecretsError) && e.retry_after ? [e.retry_after, 3600].min * 1000 : nil
          wait = Leases.retryable?(status) ? Leases.retry_in(d[2], d[0], now_ms.call, after, rand) : nil
          reread ||= wait.nil? && Leases.rereads?(status)
        end
        if wait
          d[1] = monotonic + wait / 1000.0
        else
          due.delete(lease)
        end
      end
      reread
    end

    # How long a watch waits after a round that failed (+failures+ in a row), as @roll/secrets
    # does: 1 s doubling with each failure, with jitter, never past +every+; at least a 429's
    # +Retry-After+ (at most an hour); and a refused token (401, 403) all of +every+, since asking
    # again soon won't change it. :nodoc:
    def self.watch_backoff(error, failures, every)
      d = [every.to_f, 2.0**([failures - 1, 20].min)].min
      backoff = d / 2 + rand * d / 2
      return backoff unless error.is_a?(SecretsError)
      return every.to_f if [401, 403].include?(error.status)
      return [[error.retry_after, 3600].min.to_f, backoff].max if error.status == 429 && error.retry_after
      backoff
    end

    # One path segment, percent-encoded. :nodoc:
    def self.escape(s)
      URI.encode_www_form_component(s.to_s).gsub("+", "%20")
    end

    # A request with the client's token, its answer parsed (+raw+: the text). +wait+: seconds the
    # server may hold it (a long poll), added to the timeout. :nodoc:
    def call(method, path, body = nil, raw: false, wait: 0)
      authed { |token| send_request(token, method, path, body, raw: raw, wait: wait) }
    end

    # One request with +token+: the parsed answer, or a SecretsError. :nodoc:
    def send_request(token, method, path, body = nil, raw: false, wait: 0)
      data = body.nil? ? nil : JSON.generate(body)
      headers = {}
      headers["Authorization"] = "Bearer #{token}" unless token.to_s.empty?
      headers["Content-Type"] = "application/json" if data
      status, text, _etag, reason, retry_after = request(method, @api + path, headers, data, wait: wait)
      raise error(status, reason, text, retry_after) unless status.between?(200, 299)
      return text if raw
      text.empty? ? nil : parse_answer(text)
    end

    # A success's body, parsed. One that doesn't parse (a proxy's page, a body cut short) is a
    # SecretsError that quotes none of it: JSON::ParserError's message holds the text, so it's
    # neither the message nor the +cause+. :nodoc:
    def parse_answer(text)
      parsed = begin
        JSON.parse(text)
      rescue JSON::ParserError
        nil
      end
      raise SecretsError.new("the answer isn't JSON", 0, "invalid"), cause: nil if parsed.nil? && text.strip != "null"
      parsed
    end

    private

    # +yield+s the client's token. A logged-in client's is renewed first when it's ending, and when
    # the server refuses it (revoked, ended early): one new login, then once more.
    def authed
      return yield(@token) if @relogin.nil?
      token = @relogin.token(self)
      begin
        yield(token)
      rescue SecretsError => e
        raise unless e.status == 401
        yield(@relogin.token(self, stale: token))
      end
    end

    # Kept for +cache_ttl+, then asks for what changed since the kept answer (+…/values/delta+; the
    # full set when nothing is kept). Where that fails, a conditional read: a 304 keeps the values.
    # +e+ is the environment's route, +q+ the query. +keep_dynamic+: read with +dynamic=false+, so
    # naming dynamic keys holds no credential. +delta+: false for references as written, which the
    # delta route doesn't read.
    def cached(e, q, keep_dynamic:, delta:)
      url = e + "/values" + q
      hit = @cache_lock.synchronize { @cache[url] }
      return hit[0].values if hit && @clock.call - hit[1] < @cache_ttl
      off = hit ? hit[0].off : !delta
      if !off && !@no_delta
        h = hit ? hit[0].dup : Held.empty
        v = try_delta(e + "/values/delta" + q, h)
        if v
          keep(url, h, keep_dynamic)
          return v
        end
        off = h.off
      end
      authed { |token| revalidate(url, token, hit, off, keep_dynamic) }
    end

    # One conditional read of +url+ with +token+: a 304 keeps +hit+'s values. +off+: the folder's
    # claims are past what rolld takes, kept with the answer.
    def revalidate(url, token, hit, off, keep_dynamic)
      headers = {}
      headers["Authorization"] = "Bearer #{token}" unless token.to_s.empty?
      headers["If-None-Match"] = "\"#{hit[0].digest}\"" if hit && !hit[0].digest.empty?
      status, text, etag, reason, retry_after = request("GET", @api + url + (url.include?("?") ? "&" : "?") + "digest=1", headers, nil)
      if status == 304 && hit
        k = hit[0].dup
        k.off = off
        keep(url, k, keep_dynamic)
        return k.values
      end
      raise error(status, reason, text, retry_after) unless status.between?(200, 299)
      parsed = parse_answer(text)
      raise SecretsError.new("the answer isn't a JSON object", 0, "invalid"), cause: nil unless parsed.is_a?(Hash)
      v = Values.of(parsed)
      etag = etag.to_s.delete_prefix("W/").delete('"')
      v = v.with(v.values, etag) if v.digest.empty?
      keep(url, Held.new(v, etag, "", {}, off), keep_dynamic)
      v
    end

    # Keeps an answer for +cache_ttl+, unless it holds dynamic credentials (they end with their
    # lease; with +dynamic=false+ there are none, only their names) or a key that didn't resolve
    # (the digest may not move when the link recovers). Past +cache_size+, the folder read longest
    # ago goes.
    def keep(url, held, keep_dynamic)
      v = held.values
      @cache_lock.synchronize do
        if (!v.dynamic.empty? && !keep_dynamic) || !v.problems.empty?
          @cache.delete(url)
        else
          if @cache_size.positive? && !@cache.key?(url) && @cache.size >= @cache_size
            @cache.delete(@cache.min_by { |_, (_, at)| at }[0])
          end
          @cache[url] = [held, @clock.call]
        end
      end
    end

    # Every kept read goes: a reference or an import elsewhere may follow the key just written.
    def drop_cache
      @cache_lock.synchronize { @cache.clear }
    end

    # A fresh read of the values through the delta route, keeping the answer in +held+. Any failure
    # of the delta reads in full (a rolld without the route: from then on).
    def delta_values(env, path, held)
      if !held.off && !@no_delta
        e = env_path(env)
        v = try_delta(e + "/values/delta" + query(path: path), held)
        if v
          # The newest answer: a kept one for the folder goes.
          @cache_lock.synchronize { @cache.delete(e + "/values" + query(path: path)) }
          return Marshal.load(Marshal.dump(v))
        end
      end
      values(env, path: path, fresh: true)
    end

    # +read_delta+, or nil where it fails and the caller reads in full instead: a rolld without the
    # route (404, 405) from then on, a claim past what it takes (413) for that folder, anything else
    # this once.
    def try_delta(url, held)
      read_delta(url, held)
    rescue SecretsError => e
      if [404, 405].include?(e.status)
        @no_delta = true
      elsif e.status == 413
        held.off = true
      end
      nil
    rescue StandardError
      nil
    end

    # Asks +url+ (+…/values/delta?…+) for what changed since the answer +held+ holds and merges it
    # in, leaving the new answer in +held+: the full set when it holds nothing it may claim (nothing
    # yet, problems, no basis) or when rolld answers it. On any failure +held+ holds nothing, so the
    # next claim asks for the full set.
    def read_delta(url, held)
      claim = {}
      if held.values && !held.basis.empty? && held.values.problems.empty?
        claim = { "digest" => held.digest, "basis" => held.basis, "stamps" => held.stamps }
      end
      begin
        a = call("POST", url, claim) || {}
      rescue StandardError
        held.clear!
        raise
      end
      v = Values.of(a)
      stamps = (a["stamps"] || {}).to_h
      values = v.values
      if a["delta"] == true && held.values
        values = held.values.values.dup
        kept = held.stamps.dup
        (a["removed"] || []).each do |k|
          values.delete(k)
          kept.delete(k)
        end
        values.merge!(v.values)
        stamps = kept.merge!(stamps)
      end
      v = v.with(values, a["digest"].to_s)
      held.values = v
      held.digest = v.digest
      held.basis = a["basis"].to_s
      held.stamps = stamps
      v
    end

    # Whether +api+ is plain +http://+ to anything but this machine: a token sent there crosses the
    # network in the clear.
    def self.plain_http_elsewhere?(api)
      u = URI(api)
      return false unless u.scheme&.downcase == "http"
      host = u.hostname.to_s.downcase
      return false if host == "localhost"
      begin
        !IPAddr.new(host).loopback?
      rescue IPAddr::InvalidAddressError
        true
      end
    rescue URI::InvalidURIError
      false
    end

    # The transport's errors: no answer from roll (the network, TLS, a connection cut off).
    TRANSPORT = [SocketError, SystemCallError, IOError, Net::ProtocolError, Net::HTTPBadResponse, OpenSSL::SSL::SSLError].freeze
    RETRY = 0.25

    # +request_once+, a read tried again +retries+ times when roll didn't answer or answered 5xx. No
    # answer is a SecretsError (status 0, +io+ or +timeout+, the transport's error as its +cause+),
    # named by its kind only: never the URL or a token.
    def request(method, url, headers, data, wait: 0)
      read = method == "GET"
      seq = @seq_lock.synchronize { @seq }
      headers = headers.merge("X-Roll-Min-Seq" => seq.to_s) unless seq.zero?
      attempt = 0
      loop do
        begin
          answer = request_once(method, url, headers, data, wait: wait)
          return answer unless read && answer[0] >= 500 && attempt < @retries
        rescue Timeout::Error
          raise SecretsError.new("roll secrets didn't answer in time", 0, "timeout") if !read || attempt >= @retries
        rescue *TRANSPORT => e
          raise SecretsError.new("roll secrets didn't answer: #{e.class.name}", 0, "io") if !read || attempt >= @retries
        end
        sleep(RETRY * (2**attempt) * (0.5 + rand))
        attempt += 1
      end
    end

    # [status, body, ETag, reason, a 429's Retry-After in seconds]: a success's body read up to ANSWER_LIMIT (more is an error), an
    # error's up to ERROR_LIMIT (the rest isn't read). Sent on this thread's kept connection; one
    # whose answer wasn't read whole, or that failed, is closed (the next request opens another).
    def request_once(method, url, headers, data, wait: 0)
      uri = URI(url)
      req = Net::HTTPGenericRequest.new(method, !data.nil?, true, uri.request_uri, headers)
      req.body = data if data
      http = session(uri)
      http.read_timeout = @timeout + wait
      whole = false
      answer = nil
      http.request(req) do |res|
        saw(res["X-Roll-Seq"], res["X-Roll-Region"].nil?)
        status = res.code.to_i
        limit = status.between?(200, 299) ? ANSWER_LIMIT : ERROR_LIMIT
        text = String.new
        whole = true
        catch(:full) do
          res.read_body do |chunk|
            room = limit - text.bytesize
            if chunk.bytesize > room
              whole = false
              raise SecretsError.new("the answer is larger than #{ANSWER_LIMIT >> 20} MiB", 502) if limit == ANSWER_LIMIT
              text << chunk.byteslice(0, room)
              throw :full
            end
            text << chunk
          end
        end
        after = res["Retry-After"].to_s.strip if status == 429
        answer = [status, text.force_encoding(Encoding::UTF_8), res["ETag"], res.message, after&.match?(/\A\d{1,9}\z/) ? after.to_i : nil]
      end
      answer
    ensure
      drop_session(http) if http && !whole
    end

    # How far behind the kept +X-Roll-Seq+ the home's answer may be (a minute of beats; a home node's
    # answer may trail another's by a beat or two): further back, its beacon went back.
    SEQ_BACK = 60

    # Keeps an answer's +X-Roll-Seq+ when it's newer: one decimal number of 1 to 20 digits (at most
    # 2^64 - 1), as rolld takes it back; anything else is ignored. The home's answer (+home+: no
    # +X-Roll-Region+) much further back replaces it: the home's beacon went back (a restore, a
    # reset), and the kept one would send every read home.
    def saw(header, home = false)
      return unless header&.match?(/\A[0-9]{1,20}\z/)
      n = header.to_i
      return if n >= 2**64
      @seq_lock.synchronize { @seq = n if n > @seq || (home && n + SEQ_BACK < @seq) }
    end

    # This thread's connection to +uri+'s origin, kept between requests (no handshake each time):
    # Net::HTTP opens a new one when the server closed it, through the proxy the environment names
    # (+https_proxy+, +no_proxy+), and follows no redirect. Retries are this client's own (reads
    # only), never Net::HTTP's. Threads that ended leave theirs, closed, when another opens one.
    # :nodoc:
    def session(uri)
      origin = [uri.scheme, uri.host, uri.port]
      @sessions_lock.synchronize do
        kept = @sessions[Thread.current]
        return kept[1] if kept && kept[0] == origin && kept[1].started?
        @sessions.delete_if do |t, (_, h)|
          next false if t.alive? && t != Thread.current
          finish(h)
          true
        end
      end
      http = Net::HTTP.new(uri.host, uri.port)
      http.use_ssl = uri.scheme == "https"
      http.open_timeout = @timeout
      http.write_timeout = @timeout
      http.max_retries = 0
      http.start
      @sessions_lock.synchronize { @sessions[Thread.current] = [origin, http] }
      http
    end

    def drop_session(http) # :nodoc:
      @sessions_lock.synchronize { @sessions.delete(Thread.current) if @sessions[Thread.current]&.last.equal?(http) }
      finish(http)
    end

    def finish(http) # :nodoc:
      http.finish if http.started?
    rescue IOError
      nil
    end

    REDIRECTS = [301, 302, 303, 307, 308].freeze

    # The API's error and code, or the status when the body isn't one. A redirect is named by its
    # status, nothing of its body: Net::HTTP never follows one, and neither does this client (a
    # followed 307 or 308 would send the body, a login's OIDC token, wherever it points).
    def error(status, reason, text, retry_after = nil)
      if REDIRECTS.include?(status)
        return SecretsError.new("roll secrets answered #{status} #{reason}".strip + ": a redirect is never followed (the token would go with it), so set the API's URL to where it points", status, "redirect")
      end
      err = begin
        JSON.parse(text.empty? ? "{}" : text)
      rescue JSON::ParserError
        {}
      end
      err = {} unless err.is_a?(Hash)
      message = err["error"].to_s.empty? ? "#{status} #{reason}".strip : err["error"]
      SecretsError.new(message, status, err["code"], retry_after)
    end

    def env_path(env)
      "/v1/secrets/projects/#{esc(project_id)}/environments/#{esc(env)}"
    end

    def secret_path(env, key, path, suffix = "", **params)
      env_path(env) + "/secrets/" + esc(key) + suffix + query(path: path, **params)
    end

    # A query of the parameters that are set, in the order given.
    def query(**params)
      q = params.reject { |_, v| v.to_s.empty? }.map { |k, v| "#{k}=#{esc(v)}" }
      q.empty? ? "" : "?" + q.join("&")
    end

    def monotonic
      Process.clock_gettime(Process::CLOCK_MONOTONIC)
    end

    def or_root(path)
      path.to_s.empty? ? "/" : path
    end

    def esc(s)
      Client.escape(s)
    end
  end
end
