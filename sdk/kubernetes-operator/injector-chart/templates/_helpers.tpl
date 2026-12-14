{{- define "roll-secrets-injector.name" -}}
{{- if contains "roll-secrets-injector" .Release.Name }}{{ .Release.Name }}{{ else }}{{ .Release.Name }}-roll-secrets-injector{{ end }}
{{- end }}
{{- define "roll-secrets-injector.labels" -}}
app.kubernetes.io/name: roll-secrets-injector
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}
