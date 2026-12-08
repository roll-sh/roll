# frozen_string_literal: true

# A client for roll secrets (docs/secrets.md, "Consumption"), with the same surface as
# @roll/secrets, sdk/go/secrets and sdk/python/roll_secrets: an environment's values (or their
# export as text), the runtime resolve (sealed to a key only this process holds, if asked), the
# digest that moves when the values would, a watch that long-polls it and renews dynamic leases,
# one key's record, stored value, writes and TOTP code, and transit encryption keys.
#
# The standard library only (net/http, json, openssl).
#
# A client holds a roll token (+rlt_…+, roll-access's) with a rule on one project, the short-lived
# token a workload identity's login gives (+login_with_identity+, +from_env+), the operator token,
# or a person's own sign-in (+roll login+'s +rlo_…+): only that last one reads the person's personal
# overrides in +values+. +set+ and +delete+ act on the shared value.
module RollSecrets
end

require_relative "roll_secrets/version"
require_relative "roll_secrets/values"
require_relative "roll_secrets/leases"
require_relative "roll_secrets/seal"
require_relative "roll_secrets/totp"
require_relative "roll_secrets/stop"
require_relative "roll_secrets/client"
require_relative "roll_secrets/transit"
require_relative "roll_secrets/login"
