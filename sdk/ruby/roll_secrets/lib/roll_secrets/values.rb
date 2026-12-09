# frozen_string_literal: true

module RollSecrets
  # An answer that wasn't a success: its status, roll's code (nil when the body has none) and
  # message (the body's +error+, else "<status> <reason>"). Never a value. Codes a reader meets:
  # +forbidden+ (403: the token's rules don't reach it), +maker_unreachable+ (403: whoever set up
  # placeholders or chose a reference can no longer reveal there or sign in), +gone+ (410),
  # +approval_required+ (409: a protected environment's write), +unresolved+ (409: a key that
  # doesn't read).
  #
  # +retry_after+ is a 429's +Retry-After+ in seconds, when it gave one. No answer at all (the
  # network, a timeout) is status 0 with the code +io+ or +timeout+, the transport's error as its
  # +cause+, as in the other clients.
  class SecretsError < StandardError
    attr_reader :status, :code, :retry_after

    def initialize(message, status, code = nil, retry_after = nil)
      super(message)
      @status = status
      @code = code
      @retry_after = retry_after
    end
  end

  Problem = Struct.new(:key, :problem)

  # A key left out because it links a resource the environment's preview branched: roll previews
  # sets +name+ from its branch's +field+.
  Followed = Struct.new(:name, :kind, :parent, :field)

  # A linked key and what it links: the provider's resource +kind+ and the resource (+ref+). Names
  # only.
  Linked = Struct.new(:name, :kind, :ref)

  # An environment's values. +dynamic+ keys hold a credential that ends with its lease (+leases+;
  # +renew+ keeps it); a read with +dynamic: false+ leaves them out and only names them. +linked+
  # keys come from a link to a resource (+links+: each one's kind and resource); +plain+ are the
  # linked keys whose link field isn't a credential (a host, a port): logs may show them, every
  # other value is a secret. +followed+ keys link a resource a preview branched, and aren't in
  # +values+. +withheld+ are sensitive keys left out (only roll's runtimes and syncs read them);
  # +sensitive+ are those included (a runtime's read): never show them. +digest+ is the folder's
  # digest the values were read against, when the read asked for it (a cached or delta read does).
  # +lease_ends+ says when each of +leases+ ends (ms), as the lease list's +expires_at+; empty from
  # a server before it.
  #
  # +inspect+ and +to_s+ name the keys, never the values, so a log line or an error report doesn't
  # carry one.
  class Values
    FIELDS = %i[problems leases lease_ends dynamic linked links plain followed withheld sensitive].freeze

    attr_reader :values, :digest, *FIELDS

    def initialize(values:, problems: [], leases: [], lease_ends: {}, dynamic: [], linked: [], links: [], plain: [], followed: [], withheld: [], sensitive: [], digest: "")
      @values = values
      @problems = problems
      @leases = leases
      @lease_ends = lease_ends
      @dynamic = dynamic
      @linked = linked
      @links = links
      @plain = plain
      @followed = followed
      @withheld = withheld
      @sensitive = sensitive
      @digest = digest
    end

    # These values with +values+ in place of their own, read against +digest+. :nodoc:
    def with(values, digest)
      Values.new(values: values, digest: digest, **FIELDS.to_h { |f| [f, send(f)] })
    end

    # An answer's values (+values+ in place of its own: a sealed resolve's, opened); a list it
    # doesn't have is empty.
    def self.of(d, values = nil)
      d ||= {}
      list = ->(k) { (d[k] || []).to_a }
      new(
        values: values || (d["values"] || {}).to_h,
        problems: list.call("problems").map { |p| Problem.new(p["key"], p["problem"]) },
        leases: list.call("leases"),
        lease_ends: (d["lease_ends"].is_a?(Hash) ? d["lease_ends"] : {}).select { |_, x| x.is_a?(Integer) },
        dynamic: list.call("dynamic"),
        linked: list.call("linked"),
        links: list.call("links").map { |l| Linked.new(l["name"], l["kind"], l["ref"]) },
        plain: list.call("plain"),
        followed: list.call("followed").map { |f| Followed.new(f["name"], f["kind"], f["parent"], f["field"]) },
        withheld: list.call("withheld"),
        sensitive: list.call("sensitive"),
        digest: d["digest"].to_s
      )
    end

    def inspect
      "#<#{self.class.name} keys=#{@values.keys.inspect} problems=#{@problems.map(&:key).inspect} " \
        "leases=#{@leases.inspect} dynamic=#{@dynamic.inspect} linked=#{@linked.inspect} " \
        "withheld=#{@withheld.inspect} sensitive=#{@sensitive.inspect}>"
    end
    alias to_s inspect
  end

  # Where a key's record comes from: +own+ (set in the folder itself), +base+ (the environment's
  # base: its +environment+) or +import+ (an imported folder: its +environment+ and +path+, and
  # +project+ when another project shares it).
  Source = Struct.new(:kind, :environment, :path, :project)

  # One key's record as a folder sees it, never its value. +link_kind+ is the kind of the link the
  # value comes from (+postgres+, +github+…), nil for a value stored in roll; the rest of the link
  # isn't here. +expires_at+ (ms) is when the value stops working outside roll, if someone said.
  SecretInfo = Struct.new(:key, :path, :type, :version, :comment, :tags, :source, :updated_at, :updated_by, :expires_at, :link_kind, keyword_init: true) do
    def self.of(d)
      src = d["source"] || {}
      new(
        key: d["key"].to_s, path: d["path"] || "/", type: d["type"] || "shared", version: d["version"].to_i,
        comment: d["comment"].to_s, tags: (d["tags"] || []).to_a,
        source: Source.new(src["kind"] || "own", src["environment"], src["path"], src["project"]),
        updated_at: d["updated_at"].to_i, updated_by: d["updated_by"].to_s, expires_at: d["expires_at"],
        link_kind: d["link"].is_a?(Hash) ? d["link"]["kind"] : nil
      )
    end
  end

  # One change to an environment: its number in the project (+seq+), who made it (+by+) and when
  # (+at+, ms), how many +keys+ it touched and its +kind+.
  Change = Struct.new(:seq, :environment, :path, :message, :by, :at, :keys, :kind) do
    def self.of(d)
      d.is_a?(Hash) ? new(*d.values_at("seq", "environment", "path", "message", "by", "at", "keys", "kind")) : nil
    end
  end

  # What +set+ wrote: the +change+ (nil when the same value again wrote nothing), the key's new
  # record (+secret+, a Hash without the value: +version+, +fp+…) and the server's +warnings+.
  Written = Struct.new(:change, :secret, :warnings)

  # What +delete+ did: +deleted+ is false when the folder had no such key of its own.
  Deleted = Struct.new(:deleted, :change)

  # A TOTP key's code and when it stops being valid (+expires_at+ in ms since the epoch: the end of
  # its step). The code is a credential: +inspect+, +to_s+ and +pp+ (IRB's echo) leave it out.
  Totp = Struct.new(:code, :expires_at, :period) do
    def inspect
      "#<struct #{self.class.name} expires_at=#{expires_at.inspect} period=#{period.inspect}>"
    end
    alias_method :to_s, :inspect

    # Struct's own prints every member.
    def pretty_print(q)
      q.text(inspect)
    end
  end

  # A folder's last answer with every key's stamp, so a read after a change asks only for what
  # changed (+…/values/delta+, docs/secrets.md "Delta reads"): what a watch keeps, and what
  # +cache_ttl+ keeps. +off+: the folder's claim is past what rolld takes (a 413); its reads are
  # full. :nodoc:
  Held = Struct.new(:values, :digest, :basis, :stamps, :off) do
    def self.empty
      new(nil, "", "", {}, false)
    end

    def clear!
      self.values = nil
      self.digest = ""
      self.basis = ""
      self.stamps = {}
    end
  end
end
