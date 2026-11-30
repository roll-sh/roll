# frozen_string_literal: true

require "openssl"
require "uri"

module RollSecrets
  # TOTP codes (RFC 6238), as crates/roll-secrets/src/totp.rs computes them (docs/secrets.md, "TOTP
  # keys"). :nodoc:
  module TotpSeed
    ALGORITHMS = %w[SHA1 SHA256 SHA512].freeze
    BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567"

    module_function

    # [secret bytes, algorithm, digits, period] of a seed; errors never quote it.
    def parse(seed)
      seed = seed.to_s.strip
      alg = "SHA1"
      digits = 6
      period = 30
      raw = seed
      if seed[0, 10].downcase == "otpauth://"
        raise ArgumentError, "an otpauth URI must be otpauth://totp/… (HOTP isn't supported)" unless seed[0, 15].downcase == "otpauth://totp/"
        q = begin
          URI.decode_www_form(seed.split("#", 2)[0].split("?", 2)[1].to_s).to_h
        rescue ArgumentError
          raise ArgumentError, "an otpauth URI's query is badly escaped"
        end
        raw = q["secret"].to_s
        raise ArgumentError, "an otpauth URI needs ?secret=" if raw.empty?
        alg = (q["algorithm"] || "SHA1").upcase
        raise ArgumentError, "algorithm must be SHA1, SHA256 or SHA512" unless ALGORITHMS.include?(alg)
        digits = number(q["digits"], 6)
        raise ArgumentError, "digits must be 6–8" unless digits&.between?(6, 8)
        period = number(q["period"], 30)
        raise ArgumentError, "period must be 15–120 seconds" unless period&.between?(15, 120)
      end
      secret = base32(raw)
      raise ArgumentError, "a TOTP secret is 16–205 base32 characters (80–1024 bits)" unless secret.bytesize.between?(10, 128)
      [secret, alg, digits, period]
    end

    # An integer setting, +default+ when absent; nil when it isn't one.
    def number(s, default)
      return default if s.nil? || s.empty?
      s.match?(/\A\d+\z/) ? s.to_i : nil
    end

    def base32(s)
      out = String.new(encoding: Encoding::BINARY)
      buf = 0
      bits = 0
      s.delete(" ").sub(/=+\z/, "").upcase.each_char do |c|
        v = BASE32.index(c)
        raise ArgumentError, "a TOTP seed is an otpauth://totp/ URI or base32" if v.nil?
        buf = ((buf << 5) | v) & 0xffff
        bits += 5
        next if bits < 8
        bits -= 8
        out << ((buf >> bits) & 0xff)
      end
      out
    end
  end

  module_function

  # The code of +seed+ (an +otpauth://totp/+ URI, or bare base32: SHA1, 6 digits, 30 s) at +at+ (a
  # Time or Unix seconds; now by default), as the server computes it (RFC 6238): for a seed a
  # sealed resolve already gave, without asking roll for its code. A Totp; raises ArgumentError
  # for a seed that isn't one, never quoting it.
  def totp_at(seed, at = Time.now)
    secret, alg, digits, period = TotpSeed.parse(seed)
    step = at.to_i / period
    h = OpenSSL::HMAC.digest(alg, secret, [step].pack("Q>"))
    o = h.getbyte(-1) & 0x0f
    n = (h.byteslice(o, 4).unpack1("N") & 0x7fffffff) % (10**digits)
    Totp.new(n.to_s.rjust(digits, "0"), (step + 1) * period * 1000, period)
  end
end
