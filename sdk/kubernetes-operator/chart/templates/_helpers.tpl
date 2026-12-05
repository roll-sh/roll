{{- /* What the operator may do, wherever it reconciles RollSecrets. */}}
{{- define "roll-secrets-operator.rules" }}
rules:
  - apiGroups: [roll.sh]
    resources: [rollsecrets]
    verbs: [get, list, watch]
  - apiGroups: [roll.sh]
    resources: [rollsecrets/status]
    verbs: [patch]
  # A Secret names its RollSecret as owner with blockOwnerDeletion, which needs update on the
  # owner's finalizers where OwnerReferencesPermissionEnforcement is on (OpenShift, hardened
  # clusters); without it no Secret is made there.
  - apiGroups: [roll.sh]
    resources: [rollsecrets/finalizers]
    verbs: [update]
  - apiGroups: [""]
    resources: [secrets]
    verbs: [get, create, update]
  # A RollSecret outside the operator's own namespaces logs in as a service account of its own
  # namespace: a short-lived token for it, with the API's URL as audience, only once the service
  # account opts in (its roll.sh/rollsecrets annotation names the RollSecret: the operator reads it
  # first).
  - apiGroups: [""]
    resources: [serviceaccounts]
    verbs: [get]
  - apiGroups: [""]
    resources: [serviceaccounts/token]
    verbs: [create]
  # A RollSecret that stops syncing gets a Warning event (kubectl describe rollsecret).
  - apiGroups: [""]
    resources: [events]
    verbs: [create]
  # spec.rolloutRestart: what reads a Secret restarts when it changes (a workload whose
  # roll.sh/restart-on annotation names the RollSecret: the operator reads it first).
  - apiGroups: [apps]
    resources: [deployments, statefulsets, daemonsets]
    verbs: [get, patch]
{{- end }}
