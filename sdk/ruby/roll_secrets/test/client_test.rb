# frozen_string_literal: true

require "minitest/autorun"
require "pp"
require "roll_secrets"
require "tmpdir"
require_relative "fake_server"

# The secret key whose bytes are 1..32, the key of both vectors below.
VECTOR_KEY = RollSecrets::Seal.private_key((1..32).to_a.pack("C*"))

# @roll/secrets' own vector (packages/secrets/test/seal.test.ts): sealed by rolld
# (crates/roll-secrets/src/crypto.rs seal_to, through POST …/resolve with seal_to).
FROM_RUST_CONTEXT = "roll-secrets:prj_fzuo337olof3:sdk-vector:app:web"
FROM_RUST = {
  "v" => 1,
  "epk" => "9PO9fuY7QZoMBtaL5PMjpi6H10M9S1AwI39B8G0vFwU",
  "nonce" => "ksbfrm7uIhUUg1Fd",
  "ct" => "ynCWA9hcEEbY57aJSraE_2EF7dVVVHEZcQKs45UeXnOWMVc3Fg6lLgCp2YO8kBSphzOUGSYDPA1XdwZl6A7UrOU"
}.freeze

# Its seal_version 2 vector: the same values, sealed for the folder /api.
FROM_RUST_V2 = {
  "v" => 1,
  "epk" => "tlPdavb3YZY1q4NDLlEHzoaXY9yfJfyqjs_-8xU0Zlc",
  "nonce" => "pFQ_N3bty1ao5Qsw",
  "ct" => "Jyma6EjgodjfWNIok_lLow6nn_Bi4GMlvkaulkA91qcagBdp_6M_yIqi_we2qtxN7Q4Psl1UY2lCe07qr8M5VXw"
}.freeze

# A box sealed by rolld's seal_to, as a seal_version 2 resolve of prj_a's production root for
# app:web is: the same vector as sdk/go/secrets and sdk/python/roll_secrets.
CONTEXT = "roll-secrets:v2:prj_a:production:/:app:web"
BOX = {
  "v" => 1,
  "epk" => "4VGo4G8Cos9YLaeRaeO2xuzOOYy2BYe7w9MvFEJjp3Y",
  "nonce" => "ULZjxqgWrPvCD7rT",
  "ct" => "eiOEoWgfJ3dsUzohRzqbLtxVLfxr63k6nxqE-c28sVf68sWmj_IIV0rLvi8YHEM"
}.freeze

class SealedBoxesTest < Minitest::Test
  def test_no_answer_is_a_secrets_error_never_naming_the_token
    # Nothing listens on port 1: the connection is refused at once.
    c = RollSecrets::Client.new("http://127.0.0.1:1", "rlt_fake_token", project: "prj_a", retries: 0)
    e = assert_raises(RollSecrets::SecretsError) { c.values("staging") }
    assert_equal [0, "io"], [e.status, e.code]
    refute_nil e.cause
    refute_includes e.message, "rlt_fake_token"
    assert_equal "config", assert_raises(RollSecrets::SecretsError) { RollSecrets::Client.new("http://api.roll.example", "rlt_fake", insecure_http: false) }.code, "plain http:// elsewhere is refused"
  end

  def test_a_login_answered_307_is_an_error_and_where_it_points_gets_nothing
    reached = Queue.new
    elsewhere = FakeServer.new { |*req| reached << req && FakeServer.json(200, {}) }
    server = FakeServer.new { |*| FakeServer.json(307, { "error" => "fake-s3cr3t body" }, "Location" => "#{elsewhere.url}/v1/secrets/login") }
    e = assert_raises(RollSecrets::SecretsError) { RollSecrets.login(server.url, "idn_fake", "fake-oidc") }
    assert_equal [307, "redirect"], [e.status, e.code]
    assert_includes e.message, "never followed"
    refute_includes e.message, "s3cr3t"
    assert reached.empty?, "the OIDC token goes nowhere else"
  ensure
    server&.close
    elsewhere&.close
  end

  def test_a_malformed_answer_is_a_secrets_error_quoting_none_of_it
    # A 200 cut short (a proxy closed it): JSON::ParserError's message would quote the rest.
    server = FakeServer.new { |*| [200, { "Content-Type" => "application/json" }, '{"values":{"FAKE":"fake-s3cr3t'] }
    [0.0, 60.0].each do |ttl|
      c = RollSecrets::Client.new(server.url, "rlt_fake", project: "prj_a", cache_ttl: ttl)
      e = assert_raises(RollSecrets::SecretsError) { c.values("staging") }
      assert_equal [0, "invalid"], [e.status, e.code]
      assert_nil e.cause
      refute_includes "#{e.message} #{e.inspect} #{e.full_message}", "s3cr3t"
    end
  ensure
    server&.close
  end

  def test_a_box_sealed_by_roll_opens_only_for_its_context
    assert_equal "B6N8vBQgk8i3VdwbEOhstCY3StFqqFPtC9_AsrhtHHw", RollSecrets.public_key(VECTOR_KEY)
    assert_equal '{"DATABASE_URL":"postgres://app:hunter2@db/main"}', RollSecrets.open_sealed(FROM_RUST, VECTOR_KEY, FROM_RUST_CONTEXT)
    assert_equal '{"DB_URL":"postgres://db/shop"}', RollSecrets.open_sealed(BOX, VECTOR_KEY, CONTEXT)
    assert_raises(ArgumentError) { RollSecrets.open_sealed(FROM_RUST, VECTOR_KEY, "roll-secrets:prj_fzuo337olof3:sdk-vector:app:api") }
    assert_raises(ArgumentError) { RollSecrets.open_sealed(BOX, VECTOR_KEY, "roll-secrets:prj_a:staging:app:web") }
    assert_raises(ArgumentError) { RollSecrets.open_sealed(BOX, RollSecrets.generate_key, CONTEXT) }
    v2 = RollSecrets.seal_context("prj_fzuo337olof3", "sdk-vector", "/api/", " app:web")
    assert_equal '{"DATABASE_URL":"postgres://app:hunter2@db/main"}', RollSecrets.open_sealed(FROM_RUST_V2, VECTOR_KEY, v2)
    assert_raises(ArgumentError) { RollSecrets.open_sealed(FROM_RUST_V2, VECTOR_KEY, RollSecrets.seal_context("prj_fzuo337olof3", "sdk-vector", "", "app:web")) }
  end

  # roll-seal-v2-p256: the vector @roll/secrets sealed (sdk/testdata/seal-v2-p256.json) to the P-256
  # key whose secret is the bytes 1..32.
  def test_a_p256_box_opens_only_for_its_context_and_key
    vector = JSON.parse(File.read(File.join(__dir__, "..", "..", "..", "testdata", "seal-v2-p256.json")))
    key = RollSecrets::Seal.private_key((1..32).to_a.pack("C*"), p256: true)
    assert_equal vector["public_key"], RollSecrets.public_key(key)
    context = RollSecrets.seal_context("prj_fzuo337olof3", "sdk-vector", "/api", "app:web")
    assert_equal vector["values"], JSON.parse(RollSecrets.open_sealed(vector["sealed"], key, context))
    assert_raises(ArgumentError) { RollSecrets.open_sealed(vector["sealed"], key, RollSecrets.seal_context("prj_fzuo337olof3", "sdk-vector", "", "app:web")) }
    # +v+ is the curve: the box called v1, or an X25519 key, opens nothing.
    assert_raises(ArgumentError) { RollSecrets.open_sealed(vector["sealed"].merge("v" => 1), key, context) }
    assert_raises(ArgumentError) { RollSecrets.open_sealed(vector["sealed"], VECTOR_KEY, context) }
    mine = RollSecrets.generate_key(p256: true)
    assert_equal 87, RollSecrets.public_key(mine).length
    assert_raises(ArgumentError) { RollSecrets.open_sealed(vector["sealed"], mine, context) }
  end
end

# Sets ENV for one test and puts it back.
module WithEnv
  def with_env(vars)
    before = vars.keys.to_h { |k| [k, ENV[k]] }
    vars.each { |k, v| ENV[k] = v }
    yield
  ensure
    before.each { |k, v| ENV[k] = v }
  end
end

# Waits for the next item a watch hands on.
module Pop
  def pop(queue)
    deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + 5
    until Process.clock_gettime(Process::CLOCK_MONOTONIC) > deadline
      return queue.pop(true) unless queue.empty?
      sleep 0.005
    end
    flunk "timed out"
  end
end

class AWorkloadTest < Minitest::Test
  include WithEnv
  include Pop

  ENV_PATH = "/v1/secrets/projects/prj_a/environments/production"

  def test_logs_in_reads_sealed_values_and_watches_for_changes
    state = { digest: "d1", value: "one", token: "rlt_workload", logins: 0 }
    lock = Mutex.new
    server = FakeServer.new do |method, target, headers, body|
      path, = FakeServer.split(target)
      lock.synchronize do
        if method == "POST" && path == "/v1/secrets/login"
          next FakeServer.json(401, { "error" => "no identity idn_ci takes this token", "code" => "unauthorized" }) unless [body["identity"], body["token"]] == ["idn_ci", "the-oidc-token"]
          state[:logins] += 1
          next FakeServer.json(200, { "token" => state[:token], "project" => "prj_a", "expires_at" => ((Time.now.to_f + 3600) * 1000).to_i })
        end
        next FakeServer.json(401) unless headers["authorization"] == "Bearer #{state[:token]}"
        case [method, path]
        when ["POST", "#{ENV_PATH}/resolve"]
          next FakeServer.json(400) unless [body["consumer"], body["seal_to"], body["seal_version"]] == ["app:web", RollSecrets.public_key(VECTOR_KEY), 2]
          FakeServer.json(200, { "sealed" => BOX, "context" => CONTEXT, "problems" => [], "leases" => [], "dynamic" => [], "linked" => ["DB_URL"],
                                 "links" => [{ "name" => "DB_URL", "kind" => "postgres", "ref" => "pg_fake" }], "sensitive" => ["DB_URL"] })
        when ["POST", "/v1/secrets/projects/prj_a/environments/staging/resolve"]
          # Something in between answers staging's resolve with production's box.
          FakeServer.json(200, { "sealed" => BOX, "context" => CONTEXT, "problems" => [], "leases" => [], "dynamic" => [], "linked" => [] })
        when ["GET", "#{ENV_PATH}/digest"]
          FakeServer.json(200, { "digest" => state[:digest] })
        when ["GET", "#{ENV_PATH}/values"]
          FakeServer.json(200, { "values" => { "A" => state[:value] }, "problems" => [], "leases" => [] })
        else
          FakeServer.json(404)
        end
      end
    end

    with_env("ROLL_API_URL" => server.url, "ROLL_IDENTITY" => "idn_ci", "ROLL_OIDC_TOKEN" => "wrong", "ROLL_TOKEN" => nil, "ROLL_PROJECT" => nil) do
      e = assert_raises(RollSecrets::SecretsError) { RollSecrets.from_env }
      assert_equal [401, "unauthorized", "no identity idn_ci takes this token"], [e.status, e.code, e.message]
    end

    # Kept for the whole test: a new login reads the OIDC token again.
    with_env("ROLL_API_URL" => server.url, "ROLL_IDENTITY" => "idn_ci", "ROLL_OIDC_TOKEN" => "the-oidc-token", "ROLL_TOKEN" => nil, "ROLL_PROJECT" => nil) do
      c = RollSecrets.from_env
      refute_includes c.inspect, "rlt_workload", "a client's inspect never shows its token"

      sealed = c.resolve_sealed("production", "app:web", VECTOR_KEY)
      assert_equal [{ "DB_URL" => "postgres://db/shop" }, ["DB_URL"], ["DB_URL"]], [sealed.values, sealed.linked, sealed.sensitive]
      assert_equal [RollSecrets::Linked.new("DB_URL", "postgres", "pg_fake")], sealed.links, "a sealed answer's lists beside the box"
      refute_includes sealed.inspect, "postgres", "inspect names keys, never values"
      e = assert_raises(RollSecrets::SecretsError) { c.resolve_sealed("staging", "app:web", VECTOR_KEY) }
      assert_equal "sealed_context", e.code, "production's box opened as staging"

      seen = Queue.new
      stop = RollSecrets::Stop.new
      thrown = false
      watching = Thread.new do
        c.watch("production", every: 0.01, stop: stop) do |v|
          # The app's first block raises: nothing is running yet, so the same values come again.
          unless thrown
            thrown = true
            raise "the app's own failure"
          end
          seen << v.values["A"]
        end
      end
      begin
        assert_equal "one", pop(seen)
        lock.synchronize { state.update(digest: "d2", value: "two") }
        assert_equal "two", pop(seen)
        sleep 0.05
        assert seen.empty?, "an unchanged digest delivers nothing again"
        # The roll token stops working (revoked, ended): the client logs in again and keeps watching.
        lock.synchronize { state.update(digest: "d3", value: "three", token: "rlt_workload2") }
        assert_equal "three", pop(seen)
        assert_equal 2, lock.synchronize { state[:logins] }
      ensure
        stop.set
        watching.join
      end
    end
  ensure
    server&.close
  end

  def test_finds_the_oidc_token_in_a_file_or_from_github_actions
    server = FakeServer.new do |_method, target, headers, _body|
      path, q = FakeServer.split(target)
      next FakeServer.json(401) unless path == "/token" && headers["authorization"] == "Bearer fake-request-token" && q["x"] == "1"
      FakeServer.json(200, { "value" => "fake-oidc-for:#{q["audience"]}" })
    end
    settings = ->(s) { ->(k) { s.fetch(k, "") } }
    Dir.mktmpdir("roll-oidc-") do |dir|
      File.write(File.join(dir, "token"), "fake-from-file\n")
      assert_equal "fake-from-file", RollSecrets.oidc_token_from_env("https://roll.example", settings.call("ROLL_OIDC_TOKEN_FILE" => File.join(dir, "token")))
    end
    actions = settings.call("ACTIONS_ID_TOKEN_REQUEST_URL" => "#{server.url}/token?x=1", "ACTIONS_ID_TOKEN_REQUEST_TOKEN" => "fake-request-token")
    assert_equal "fake-oidc-for:https://roll.example", RollSecrets.oidc_token_from_env("https://roll.example//", actions), "the API's own URL is the audience"
    e = assert_raises(RollSecrets::SecretsError) { RollSecrets.oidc_token_from_env("https://roll.example", settings.call({})) }
    assert_equal "config", e.code
  ensure
    server&.close
  end
end

class AKeyTest < Minitest::Test
  ENV_PATH = "/v1/secrets/projects/prj_a/environments/staging"
  RECORDS = {
    "A" => { "key" => "A", "path" => "/api", "type" => "shared", "version" => 3, "comment" => "made up", "tags" => [], "link" => nil,
             "source" => { "kind" => "own" }, "updated_at" => 1, "updated_by" => "rlt_x", "expires_at" => nil },
    "B" => { "key" => "B", "path" => "/api", "type" => "shared", "version" => 1, "comment" => "", "tags" => [],
             "link" => { "kind" => "postgres", "ref" => "pg_1", "field" => "url", "mode" => "live" },
             "source" => { "kind" => "base", "environment" => "development" }, "updated_at" => 2, "updated_by" => "rlt_x", "expires_at" => nil }
  }.freeze

  def test_a_keys_record_stored_value_and_code_after_a_login_from_a_token_source
    state = { token: "rlt_reads", logins: 0, value_reads: 0 }
    server = FakeServer.new do |_method, target, headers, body|
      path, q = FakeServer.split(target)
      if path == "/v1/secrets/login"
        next FakeServer.json(401, { "error" => "no identity idn_ci takes this token" }) unless body == { "identity" => "idn_ci", "token" => "fake-oidc" }
        state[:logins] += 1
        next FakeServer.json(200, { "token" => state[:token], "project" => "prj_a", "expires_at" => ((Time.now.to_f + 3600) * 1000).to_i })
      end
      next FakeServer.json(401, { "error" => "who" }) unless headers["authorization"] == "Bearer #{state[:token]}"
      case path
      when "#{ENV_PATH}/resolve"
        FakeServer.json(403, { "error" => "whoever chose the reference in FAKE_URL can no longer reveal there", "code" => "maker_unreachable" })
      when "#{ENV_PATH}/values"
        FakeServer.json(410, { "error" => "staging was deleted", "code" => "gone" })
      when %r{\A#{ENV_PATH}/secrets/}
        next FakeServer.json(400, { "error" => "no path" }) unless q["path"] == "/api"
        case (key = path.delete_prefix("#{ENV_PATH}/secrets/"))
        when "A/value"
          state[:value_reads] += 1
          FakeServer.json(200, { "value" => q["resolve"] == "false" ? "${development.FAKE_URL}" : "fake-resolved", "problems" => [] })
        when "C/value" then FakeServer.json(200, { "problems" => [{ "key" => "C", "problem" => "sensitive: only roll's runtimes read it" }] })
        when "OTP/totp" then FakeServer.json(200, { "code" => "000042", "expires_at" => 60_000, "period" => 30 })
        else RECORDS.key?(key) ? FakeServer.json(200, RECORDS[key]) : FakeServer.json(404, { "error" => "no secret #{key} in staging:/api" })
        end
      else
        FakeServer.json(404)
      end
    end

    sourced = 0
    c = RollSecrets.login_with_identity(server.url, "idn_ci", lambda {
      sourced += 1
      "fake-oidc"
    }, cache_ttl: 3600)
    assert_equal [1, 1, "prj_a"], [sourced, state[:logins], c.project_id], "the source gives the login its OIDC token"

    a = c.secret("staging", "A", path: "/api")
    assert_equal [3, "made up", nil, RollSecrets::Source.new("own")], [a.version, a.comment, a.link_kind, a.source]
    b = c.secret("staging", "B", path: "/api")
    assert_equal ["postgres", RollSecrets::Source.new("base", "development"), false], [b.link_kind, b.source, b.respond_to?(:link)], "a link shows its kind only"
    assert_nil c.secret("staging", "NOPE", path: "/api"), "a missing key is nil"

    assert_equal "${development.FAKE_URL}", c.stored_value("staging", "A", path: "/api"), "the reference as written"
    c.stored_value("staging", "A", path: "/api")
    assert_equal 2, state[:value_reads], "never kept, whatever cache_ttl says"
    e = assert_raises(RollSecrets::SecretsError) { c.stored_value("staging", "C", path: "/api") }
    assert_equal [409, "unresolved", "C doesn't read: sensitive: only roll's runtimes read it"], [e.status, e.code, e.message]
    assert_equal 404, assert_raises(RollSecrets::SecretsError) { c.stored_value("staging", "NOPE", path: "/api") }.status

    otp = c.totp("staging", "OTP", path: "/api")
    assert_equal ["000042", 60_000, 30], [otp.code, otp.expires_at, otp.period]
    refute_includes otp.inspect, "000042", "a code is a credential: inspect leaves it out"

    # A maker who can no longer reveal, and a deleted environment: the body's code and message.
    e = assert_raises(RollSecrets::SecretsError) { c.resolve("staging", "app:web") }
    assert_equal [403, "maker_unreachable", "whoever chose the reference in FAKE_URL can no longer reveal there"], [e.status, e.code, e.message]
    e = assert_raises(RollSecrets::SecretsError) { c.values("staging") }
    assert_equal [410, "gone", "staging was deleted"], [e.status, e.code, e.message]

    # The roll token stops working (revoked, ended): the client logs in again, asking the source anew.
    state[:token] = "rlt_reads2"
    assert_equal 3, c.secret("staging", "A", path: "/api").version
    assert_equal [2, 2], [sourced, state[:logins]]
  ensure
    server&.close
  end
end

class AWriteTest < Minitest::Test
  def test_set_and_delete_write_one_key_and_drop_the_cache
    stored = { "A" => "1" }
    state = { generation: 0, reads: 0, protected: false, writes: [] }
    server = FakeServer.new do |method, target, _headers, body|
      path, q = FakeServer.split(target)
      next FakeServer.json(404, { "error" => "no route" }) if path.end_with?("/values/delta")
      if path.end_with?("/values")
        state[:reads] += 1
        # PW is a dynamic link's: dynamic=false leaves it out and names it.
        no_dynamic = q["dynamic"] == "false"
        next FakeServer.json(200, { "values" => no_dynamic ? stored.dup : stored.merge("PW" => "fake-issued"), "problems" => [],
                                    "leases" => no_dynamic ? [] : ["lse_1"], "dynamic" => ["PW"], "linked" => [] }, "ETag" => "\"g#{state[:generation]}\"")
      end
      key = path.split("/").last
      next FakeServer.json(400, { "error" => "no path" }) unless q["path"] == "/api"
      next FakeServer.json(409, { "error" => "production is protected: open a change request", "code" => "approval_required" }) if state[:protected]
      change = { "seq" => state[:generation] += 1, "environment" => "production", "path" => "/api", "message" => "", "by" => "rlt_test", "at" => 0, "keys" => 1, "kind" => "write" }
      if method == "PUT"
        state[:writes] << body
        stored[key] = body["value"]
        next FakeServer.json(200, { "change" => change, "secret" => { "key" => key, "version" => 2 }, "warnings" => [] })
      end
      next FakeServer.json(404, { "error" => "no secret #{key} in production:/api" }) unless stored.key?(key)
      stored.delete(key)
      FakeServer.json(200, { "change" => change, "secret" => nil, "warnings" => [] })
    end
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1", cache_ttl: 3600)

    before = c.values("production", dynamic: false)
    assert_equal [{ "A" => "1" }, ["PW"], []], [before.values, before.dynamic, before.leases], "dynamic: false leaves the dynamic key out"
    c.values("production", dynamic: false)
    assert_equal 1, state[:reads], "and holds no credential, so it's kept"

    w = c.set("production", "B", "fake-value-1", path: "/api", comment: "made up")
    assert_equal [1, 2, []], [w.change.seq, w.secret["version"], w.warnings]
    assert_equal [{ "value" => "fake-value-1", "link" => nil, "comment" => "made up" }], state[:writes]
    assert_equal "fake-value-1", c.values("production", dynamic: false).values["B"], "a set drops the cache"

    assert_equal [true, 2], c.delete("production", "B", path: "/api").then { |d| [d.deleted, d.change.seq] }
    assert_nil c.values("production", dynamic: false).values["B"], "a delete drops the cache"
    assert_equal RollSecrets::Deleted.new(false, nil), c.delete("production", "B", path: "/api"), "a missing key is no change"

    state[:protected] = true
    e = assert_raises(RollSecrets::SecretsError) { c.set("production", "C", "fake-value-2", path: "/api") }
    assert_equal [409, "approval_required"], [e.status, e.code]
    refute_includes "#{e.message}#{e.full_message}#{e.inspect}", "fake-value-2", "the value is in no error"
  ensure
    server&.close
  end

  # Read-your-writes across regions: a write's X-Roll-Seq goes back as X-Roll-Min-Seq on later
  # reads; a malformed or smaller one never replaces the newest.
  def test_a_writes_seq_is_sent_back_on_later_reads
    answers = ["1#{"0" * 20}", "7", "5", nil]
    sent = []
    server = FakeServer.new do |method, _target, headers, _body|
      seq = answers[sent.size]
      sent << headers["x-roll-min-seq"]
      out = seq ? { "X-Roll-Seq" => seq } : {}
      next FakeServer.json(200, { "change" => nil, "secret" => { "key" => "A", "version" => 1 }, "warnings" => [] }, out) if method == "PUT"
      FakeServer.json(200, { "values" => {}, "problems" => [], "leases" => [] }, out)
    end
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1")
    c.values("production")
    c.set("production", "A", "fake-value")
    2.times { c.values("production") }
    assert_equal [nil, nil, "7", "7"], sent
  ensure
    server&.close
  end
end

class ACacheTest < Minitest::Test
  def test_values_are_kept_revalidated_and_never_kept_with_dynamic_credentials
    state = { digest: "d1", value: "1", dynamic: [], exports: 0 }
    asked = []
    server = FakeServer.new do |_method, target, headers, _body|
      path, q = FakeServer.split(target)
      next FakeServer.json(404, { "error" => "no route" }) if path.end_with?("/values/delta") # a rolld without delta reads
      if q["format"]
        state[:exports] += 1
        next [200, { "Content-Type" => "text/plain" }, "A=#{state[:value]}\n"]
      end
      tag = headers["if-none-match"]
      asked << tag
      next FakeServer.json(400) unless q["digest"] == "1"
      digest = state[:digest]
      next [304, { "ETag" => "\"#{digest}\"" }, ""] if tag == "\"#{digest}\""
      value = q["resolve"] == "false" ? "${shared.FAKE}" : state[:value]
      FakeServer.json(200, { "values" => { "A" => value }, "problems" => [], "leases" => [], "dynamic" => state[:dynamic], "linked" => [] }, "ETag" => "\"#{digest}\"")
    end
    clock = 0.0
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1", cache_ttl: 20, cache_size: 1, clock: -> { clock })

    assert_equal ["1", "1", 1], [c.values("production").values["A"], c.values("production").values["A"], asked.size]
    clock += 25
    assert_equal "1", c.values("production").values["A"]
    assert_equal ['"d1"'], asked[1..], "revalidated: a 304 keeps them"
    assert_equal ["A=1\n", "A=1\n", 2], [c.export("production", "dotenv"), c.export("production", "dotenv"), state[:exports]], "an export is never kept"

    assert_equal "${shared.FAKE}", c.values("production", resolve: false).values["A"], "references as written: a folder of its own"
    c.values("production")
    assert_equal [4, nil], [asked.size, asked.last], "past cache_size, the folder read longest ago went"

    clock += 25
    state.update(digest: "d2", value: "2", dynamic: ["PW"])
    assert_equal ["2", "2", 6], [c.values("production").values["A"], c.values("production").values["A"], asked.size]
  ensure
    server&.close
  end
end

class AWatchDeltaTest < Minitest::Test
  include Pop

  # The watch long-polls the digest (a change arrives though +every+ is long). After a one-key
  # change it reads only what changed (+…/values/delta+: each key's stamp is its version, the basis
  # fixed), hands on the whole folder with the newest answer's lists; an older rolld (a 404 on the
  # route) is read in full.
  def test_a_change_long_polls_reads_through_the_delta_and_an_older_rolld_reads_in_full
    lock = Mutex.new
    state = { values: { "A" => "1", "B" => "2" }, versions: { "A" => 1, "B" => 1 }, sensitive: [], route: true, deltas: [], full: 0, polls: [], closing: false }
    digest = -> { "d" + state[:versions].sort.map(&:join).join }
    lists = -> { { "problems" => [], "leases" => [], "dynamic" => [], "linked" => ["A"], "links" => [{ "name" => "A", "kind" => "postgres", "ref" => "pg_fake" }], "plain" => ["A"], "sensitive" => state[:sensitive] } }
    server = FakeServer.new do |method, target, _headers, body|
      path, q = FakeServer.split(target)
      if path.end_with?("/digest")
        lock.synchronize { state[:polls] << q.slice("since", "wait") }
        # Held until the digest moves, the wait runs out or the test ends.
        deadline = Process.clock_gettime(Process::CLOCK_MONOTONIC) + q["wait"].to_i
        sleep 0.01 while q["since"] && lock.synchronize { q["since"] == digest.call && !state[:closing] } && Process.clock_gettime(Process::CLOCK_MONOTONIC) < deadline
        next FakeServer.json(200, { "digest" => lock.synchronize { digest.call } })
      end
      lock.synchronize do
        if method == "GET" && path.end_with?("/values")
          state[:full] += 1
          FakeServer.json(200, { "values" => state[:values].dup }.merge(lists.call))
        elsif path.end_with?("/values/delta") && state[:route]
          delta = body["basis"] == "b1"
          held = body["stamps"] || {}
          keys = state[:values].keys.sort.select { |k| !delta || held[k] != state[:versions][k].to_s }
          state[:deltas] << keys
          FakeServer.json(200, { "delta" => delta, "digest" => digest.call, "basis" => "b1", "values" => state[:values].slice(*keys), "removed" => [],
                                 "stamps" => keys.to_h { |k| [k, state[:versions][k].to_s] } }.merge(lists.call))
        else
          FakeServer.json(404, { "error" => "not found" })
        end
      end
    end
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1")
    seen = Queue.new
    stop = RollSecrets::Stop.new
    watching = Thread.new { c.watch("production", every: 30, stop: stop) { |v| seen << v } }
    first = pop(seen)
    assert_equal [{ "A" => "1", "B" => "2" }, ["A"], [RollSecrets::Linked.new("A", "postgres", "pg_fake")], []], [first.values, first.plain, first.links, first.sensitive]
    lock.synchronize { state[:values]["B"], state[:versions]["B"], state[:sensitive] = "3", 2, ["B"] }
    second = pop(seen)
    assert_equal [{ "A" => "1", "B" => "3" }, ["B"]], [second.values, second.sensitive], "the delta's lists are the folder's"
    lock.synchronize do
      assert_equal [[%w[A B], ["B"]], 0], [state[:deltas], state[:full]], "only B came back, merged into what the watch held"
      assert_equal [{}, { "since" => "dA1B1", "wait" => "25" }], state[:polls].first(2), "a plain read, then long polls"
      state[:route] = false
      state[:values]["A"], state[:versions]["A"] = "9", 2
    end
    assert_equal({ "A" => "9", "B" => "3" }, pop(seen).values)
    assert_equal 1, state[:full], "a 404 reads in full"
  ensure
    stop&.set
    lock&.synchronize { state[:closing] = true }
    watching&.join
    server&.close
  end
end

class AWatchAfterAFailedReadTest < Minitest::Test
  include Pop

  # A watch whose values read fails after the digest moved waits before asking again (here a 429's
  # Retry-After), rather than going digest, values, failure as fast as the round trip allows.
  def test_waits_before_asking_again
    lock = Mutex.new
    now = -> { Process.clock_gettime(Process::CLOCK_MONOTONIC) }
    state = { digest: "d1", limited: false, refused: nil, digests: [], reads: [] }
    server = FakeServer.new do |_method, target, _headers, _body|
      path, = FakeServer.split(target)
      lock.synchronize do
        if path.end_with?("/digest")
          state[:digests] << now.call
          next FakeServer.json(200, { "digest" => state[:digest] })
        end
        state[:reads] << now.call
        if state[:limited]
          state[:refused] ||= now.call
          next FakeServer.json(429, { "error" => "too many reads", "code" => "rate_limited" }, { "Retry-After" => "1" })
        end
        FakeServer.json(200, { "values" => { "A" => state[:digest] }, "problems" => [], "leases" => [] })
      end
    end
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1")
    seen = Queue.new
    errors = Queue.new
    stop = RollSecrets::Stop.new
    watching = Thread.new { c.watch("production", every: 0.005, stop: stop, on_error: ->(e) { errors << e }) { |v| seen << v.values["A"] } }
    assert_equal "d1", pop(seen)
    lock.synchronize { state.update(digest: "d2", limited: true) }
    e = pop(errors)
    assert_equal [429, 1], [e.status, e.retry_after]
    sleep 0.6
    lock.synchronize do
      # The digest still differs from what the watch holds, but nothing was asked meanwhile.
      assert_empty state[:digests].select { |t| t > state[:refused] }, "asked again before Retry-After"
      state[:limited] = false
    end
    assert_equal "d2", pop(seen)
    assert_operator lock.synchronize { state[:reads].last - state[:refused] }, :>=, 0.95
  ensure
    stop&.set
    watching&.join
    server&.close
  end
end

class AWatchAfterAChangeThatDidntResolveTest < Minitest::Test
  include Pop

  # The first read after the digest moved has a problem (a link down for a moment); the watch reads
  # it again after a backoff, though the digest doesn't move again, as +roll run --watch+ does.
  def test_reads_it_again_though_the_digest_stays
    lock = Mutex.new
    state = { digest: "d1", broken: false }
    server = FakeServer.new do |_method, target, _headers, _body|
      path, = FakeServer.split(target)
      lock.synchronize do
        next FakeServer.json(200, { "digest" => state[:digest] }) if path.end_with?("/digest")
        if state[:broken]
          state[:broken] = false
          next FakeServer.json(200, { "values" => {}, "problems" => [{ "key" => "DB_PASSWORD", "problem" => "the link didn't answer" }], "leases" => [] })
        end
        FakeServer.json(200, { "values" => { "DB_PASSWORD" => "fake-#{state[:digest]}" }, "problems" => [], "leases" => [] })
      end
    end
    c = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1")
    seen = Queue.new
    errors = Queue.new
    stop = RollSecrets::Stop.new
    watching = Thread.new { c.watch("production", every: 0.05, stop: stop, on_error: ->(e) { errors << e }) { |v| seen << v.values["DB_PASSWORD"] } }
    assert_equal "fake-d1", pop(seen)
    lock.synchronize { state.update(digest: "d2", broken: true) }
    assert_equal "unresolved", pop(errors).code
    assert_equal "fake-d2", pop(seen), "the change was never read again"
  ensure
    stop&.set
    watching&.join
    server&.close
  end
end

class TotpTest < Minitest::Test
  B32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"

  def test_codes_match_rfc_6238s_vectors
    b32 = ->(s) { s.unpack1("B*").scan(/.{1,5}/).map { |c| B32[c.ljust(5, "0").to_i(2)] }.join }
    # RFC 6238, Appendix B: each algorithm's own test seed, 8 digits, 30 s steps.
    seeds = { "SHA1" => "12345678901234567890", "SHA256" => "12345678901234567890123456789012", "SHA512" => "1234567890" * 6 + "1234" }
    vectors = [[59, %w[94287082 46119246 90693936]], [1_111_111_109, %w[07081804 68084774 25091201]],
               [1_234_567_890, %w[89005924 91819424 93441116]], [20_000_000_000, %w[65353130 77737706 47863826]]]
    seeds.each_with_index do |(alg, seed), i|
      uri = "otpauth://totp/roll:test?secret=#{b32.call(seed)}&algorithm=#{alg}&digits=8"
      vectors.each { |at, codes| assert_equal codes[i], RollSecrets.totp_at(uri, at).code, "#{alg} at #{at}" }
    end
    # Bare base32: SHA1, 6 digits, 30 s.
    t = RollSecrets.totp_at("gezd gnbv gy3t qojq gezd gnbv gy3t qojq", 59.5)
    assert_equal ["287082", 60_000, 30], [t.code, t.expires_at, t.period]
    refute_includes t.pretty_inspect, "287082", "pp and IRB's echo leave the code out"
    e = assert_raises(ArgumentError) { RollSecrets.totp_at("otpauth://totp/x?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=9") }
    assert_equal "digits must be 6–8", e.message
  end
end

class ATransitKeyTest < Minitest::Test
  def test_sends_base64_and_decrypts_back_to_the_same_bytes
    sent = []
    # A transit endpoint that "encrypts" by echoing: enough to check the encoding both ways.
    server = FakeServer.new do |_method, path, _headers, body|
      sent << { "path" => path }.merge(body)
      out = path.end_with?("/encrypt") ? { "ciphertext" => "roll:v1:#{body["plaintext"]}" } : { "plaintext" => body["ciphertext"].delete_prefix("roll:v1:") }
      FakeServer.json(200, out)
    end
    cards = RollSecrets::Client.new(server.url, "rlt_test", project: "prj_1").transit("cards")

    ct = cards.encrypt("héllo ✓", "order:42")
    assert_equal({ "path" => "/v1/secrets/projects/prj_1/transit/cards/encrypt", "plaintext" => "aMOpbGxvIOKckw==", "context" => "order:42" }, sent[0])
    assert_equal "héllo ✓", cards.decrypt(ct, "order:42").force_encoding(Encoding::UTF_8)
    raw = [0, 255, 128, 7].pack("C*")
    assert_equal raw, cards.decrypt(cards.encrypt(raw))
  ensure
    server&.close
  end
end

class TheRenewalScheduleTest < Minitest::Test
  # sdk/testdata/lease-schedule.json: the cases roll run --watch and every client check.
  def test_matches_every_clients_cases
    cases = JSON.parse(File.read(File.join(__dir__, "..", "..", "..", "testdata", "lease-schedule.json")))
    same = ->(want, got, c) { want.nil? ? assert_nil(got, c.inspect) : assert_equal(want, got, c.inspect) }
    cases["renew"].each { |c| same.call(c["in"], RollSecrets::Leases.renew_in(c["end"], c["now"]), c) }
    cases["retry"].each { |c| same.call(c["in"], RollSecrets::Leases.retry_in(c["failures"], c["end"], c["now"], c["retry_after"], c["random"]), c) }
    cases["retryable"].each { |c| assert_equal c["retry"], RollSecrets::Leases.retryable?(c["status"]), c.inspect }
    cases["retryable"].each { |c| assert_equal c["reread"], RollSecrets::Leases.rereads?(c["status"]), c.inspect }
  end
end

class AWatchsLeasesTest < Minitest::Test
  include Pop

  # A lease the answer says ends in 1.5 s is renewed at two thirds of that (not at once, nor every
  # +renew_every+); with +revoke_on_stop+, the lease a change replaced is revoked, and the last one
  # when the watch stops.
  def test_are_renewed_before_they_end_and_revoked_when_replaced_and_at_the_stop
    lock = Mutex.new
    state = { n: 1, renewed: [], revoked: [] }
    now_ms = -> { (Time.now.to_f * 1000).to_i }
    server = FakeServer.new do |method, target, _headers, _body|
      path, = FakeServer.split(target)
      lock.synchronize do
        lease = "lse_#{state[:n]}"
        if path.end_with?("/digest")
          FakeServer.json(200, { "digest" => "d#{state[:n]}" })
        elsif path.end_with?("/renew")
          state[:renewed] << Process.clock_gettime(Process::CLOCK_MONOTONIC)
          FakeServer.json(200, { "expires_at" => now_ms.call + 600_000 })
        elsif method == "DELETE"
          state[:revoked] << path.split("/").last
          FakeServer.json(200, {})
        elsif path.end_with?("/values")
          FakeServer.json(200, { "values" => { "API_KEY" => "fake-key-#{lease}" }, "problems" => [], "leases" => [lease], "lease_ends" => { lease => now_ms.call + 1500 } })
        else
          FakeServer.json(404, { "error" => "no delta here" })
        end
      end
    end
    c = RollSecrets::Client.new(server.url, "rlt_fake", project: "prj_1")
    seen = Queue.new
    stop = RollSecrets::Stop.new
    began = Process.clock_gettime(Process::CLOCK_MONOTONIC)
    watching = Thread.new { c.watch("staging", every: 0.05, renew_every: 0.01, stop: stop, revoke_on_stop: true) { |v| seen << v.leases } }
    assert_equal ["lse_1"], pop(seen)
    sleep 0.01 until lock.synchronize { state[:renewed].any? } || Process.clock_gettime(Process::CLOCK_MONOTONIC) - began > 4
    sleep 0.1
    lock.synchronize do
      assert_equal 1, state[:renewed].size, "renewed once: the renewal's answer says when it ends"
      assert_operator state[:renewed][0] - began, :>=, 0.9, "renewed at two thirds of its 1.5 s, not at once"
      state[:n] = 2
    end
    assert_equal ["lse_2"], pop(seen)
    sleep 0.01 until lock.synchronize { state[:revoked].any? } || Process.clock_gettime(Process::CLOCK_MONOTONIC) - began > 8
    stop.set
    watching.join
    assert_equal %w[lse_1 lse_2], state[:revoked]
  ensure
    stop&.set
    watching&.join
    server&.close
  end
end
