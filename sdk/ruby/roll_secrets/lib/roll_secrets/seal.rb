# frozen_string_literal: true

require "openssl"

module RollSecrets
  # Sealed boxes, as crates/roll-seal makes them: +v+ 1 is roll-seal-v1, X25519 between a fresh key
  # pair and the recipient's 32-byte key; +v+ 2 is roll-seal-v2-p256, ECDH on P-256 with the
  # recipient's 65-byte uncompressed point (what a FIPS build of rolld seals with). Both then take
  # HKDF-SHA256 with salt epk ‖ recipient and the format's name as info into an AES-256-GCM key, a
  # random 12-byte nonce, and the context as the associated data.
  #
  # Ruby's own openssl does all of it. Keys go in and out through DER rather than the raw-key
  # methods, which only openssl gem 3.1 and later have.
  module Seal
    INFO = { 1 => "roll-seal-v1", 2 => "roll-seal-v2-p256" }.freeze
    PRIVATE_DER = ["302e020100300506032b656e04220420"].pack("H*").freeze
    PUBLIC_DER = ["302a300506032b656e032100"].pack("H*").freeze
    # RFC 5915's ECPrivateKey on prime256v1, the public key left for openssl to derive.
    P256_PRIVATE_DER = ["30310201010420", "a00a06082a8648ce3d030107"].map { |h| [h].pack("H*").freeze }.freeze
    P256_PUBLIC_DER = ["3059301306072a8648ce3d020106082a8648ce3d030107034200"].pack("H*").freeze

    module_function

    def b64(bytes)
      [bytes].pack("m0").tr("+/", "-_").delete("=")
    end

    def unb64(s)
      s = s.to_s.tr("-_", "+/")
      (s + "=" * (-s.length % 4)).unpack1("m0")
    end

    # A key from its 32 raw secret bytes: X25519's, or with +p256+ a P-256 scalar (big-endian).
    def private_key(raw, p256: false)
      raise ArgumentError, "a seal secret key is 32 bytes" unless raw.bytesize == 32
      return OpenSSL::PKey.read(PRIVATE_DER + raw.b) unless p256
      OpenSSL::PKey.read(P256_PRIVATE_DER[0] + raw.b + P256_PRIVATE_DER[1])
    end

    def p256?(key)
      key.is_a?(OpenSSL::PKey::EC) && key.group.curve_name == "prime256v1"
    end

    def public_bytes(key)
      return key.public_key.to_octet_string(:uncompressed) if p256?(key)
      key.public_to_der.byteslice(PUBLIC_DER.bytesize, 32)
    end

    def public_from(raw, p256: false)
      OpenSSL::PKey.read((p256 ? P256_PUBLIC_DER : PUBLIC_DER) + raw.b)
    end
  end

  module_function

  # A key a sealed resolve is sealed to: X25519, or with +p256+ a P-256 key (roll-seal-v2-p256,
  # which a FIPS build of rolld needs). Keep it in the process.
  def generate_key(p256: false)
    p256 ? OpenSSL::PKey::EC.generate("prime256v1") : OpenSSL::PKey.generate_key("X25519")
  end

  # The base64url public key of +key+: what +resolve_sealed+ sends (X25519's 32 bytes, or P-256's
  # 65-byte uncompressed point).
  def public_key(key)
    Seal.b64(Seal.public_bytes(key))
  end

  # The associated data rolld seals a resolve's values with when asked for +seal_version+ 2
  # (crates/roll-secrets/src/api.rs, +resolve+): the folder in its one spelling, so a box for
  # another folder of +env+ doesn't open as this one.
  def seal_context(project, env, path, consumer)
    folder = path.to_s.empty? ? "/" : path.to_s
    folder = folder.delete_suffix("/") if folder.length > 1
    "roll-secrets:v2:#{project}:#{env}:#{folder}:#{consumer.to_s.strip}"
  end

  # Opens a box (+v+, +epk+, +nonce+, +ct+) sealed to +key+ for +context+ (a +v+ 1 box with an X25519
  # key, a +v+ 2 box with a P-256 key); raises ArgumentError when it doesn't open.
  def open_sealed(box, key, context)
    box = box.transform_keys(&:to_s)
    epk = Seal.unb64(box.fetch("epk"))
    nonce = Seal.unb64(box.fetch("nonce"))
    ct = Seal.unb64(box.fetch("ct"))
    v = box["v"]
    raise ArgumentError unless v.is_a?(Integer) && [1, 2].include?(v) && nonce.bytesize == 12 && ct.bytesize >= 16
    p256 = v == 2
    raise ArgumentError unless Seal.p256?(key) == p256 && epk.bytesize == (p256 ? 65 : 32)
    shared = key.derive(Seal.public_from(epk, p256: p256))
    raise ArgumentError if shared.bytes.all?(&:zero?)
    k = OpenSSL::KDF.hkdf(shared, salt: epk + Seal.public_bytes(key), info: Seal::INFO[v], length: 32, hash: "SHA256")
    c = OpenSSL::Cipher.new("aes-256-gcm").decrypt
    c.key = k
    c.iv = nonce
    c.auth_tag = ct.byteslice(-16, 16)
    c.auth_data = context.to_s.b
    c.update(ct.byteslice(0, ct.bytesize - 16)) + c.final
  rescue StandardError
    # Any failure is the same answer.
    raise ArgumentError, "the box doesn't open"
  end
end
