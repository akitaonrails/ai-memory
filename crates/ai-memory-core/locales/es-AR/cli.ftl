## Human-facing command output. Keep flags, paths and identifiers verbatim.

cli-audit-contamination-no-structural-contamination-found-no-session-mis-bucketed-by-cwd-no-project = No se encontró contaminación estructural (ninguna sesión asignada al proyecto equivocado por el cwd, ninguna colisión de nombres de proyecto).
cli-audit-contamination-contamination-audit-session-s-mis-bucketed-project-s-with-a-colliding-name = Auditoría de contaminación: { $value0 } sesión(es) mal asignada(s), { $value1 } proyecto(s) con nombre en colisión.
cli-audit-contamination-session-landed-in-but-its-cwd-resolves-to-project = { "  " }[{ $value0 }] la sesión { $value1 } quedó en { $value2 }/{ $value3 }, pero su cwd ({ $value4 }) resuelve al proyecto { $value5 }
cli-audit-contamination-project-page-s-session-s-last-activity-collides-by-with-add-a-ai-memory-toml = { "  " }[{ $value0 }] proyecto { $value1 } ({ $value2 }/{ $value3 }): { $value4 } página(s), { $value5 } sesión(es), última actividad { $value6 }; colisiona por { $value7 } con { $value8 }. Agregá un marcador `.ai-memory.toml` o ejecutá `merge-project`.
cli-audit-contamination-in = { "  " }[{ $value0 }] { $value1 } { $value2 } en { $value3 }/{ $value4 }
cli-auth-github-token-client-id-issuer-do-not-apply-to-auth-login-openai-oauth = --github-token / --client-id / --issuer no se aplican a `auth login openai-oauth`
cli-auth-issuer-applies-only-to-auth-login-oidc-device = --issuer solo se aplica a `auth login oidc-device`
cli-auth-github-token-applies-only-to-auth-login-copilot = --github-token solo se aplica a `auth login copilot`
cli-auth-open-this-url-complete = Abrí esta URL: { $value0 }
cli-auth-enter-code = Ingresá el código: { $value0 }
cli-auth-waiting-for-authorization = Esperando la autorización...
cli-auth-oidc-device-logged-in = oidc-device: sesión iniciada
cli-auth-issuer-issuer = emisor: { $value0 }
cli-auth-token-file = archivo del token: { $value0 }
cli-auth-oidc-device-logged-out = oidc-device: sesión cerrada
cli-auth-openai-oauth-token-response-did-not-include-refresh-token = la respuesta del token de openai-oauth no incluyó refresh_token
cli-auth-openai-oauth-logged-in = openai-oauth: sesión iniciada
cli-auth-account-account-id = cuenta: { $value0 }
cli-auth-openai-oauth-logged-out = openai-oauth: sesión cerrada
cli-auth-copilot-logged-in = copilot: sesión iniciada
cli-auth-copilot-logged-out = copilot: sesión cerrada
cli-auth-expires-in = vence en: { $value0 }
cli-auth-openai-oauth-not-logged-in = openai-oauth: sin sesión iniciada
cli-auth-copilot-cached-token-valid-no-github-token-stored-for-refresh = copilot: token en caché válido (no hay un token de GitHub guardado para renovarlo)
cli-auth-copilot-not-logged-in-cached-token-expired-and-no-refreshable-github-token-s = copilot: sin sesión iniciada (el token en caché venció y no hay un token de GitHub renovable guardado)
cli-auth-github-token-expires-in = el token de GitHub vence en: { $value0 }
cli-auth-cached-copilot-token-expires-in = el token de Copilot en caché vence en: { $value0 }
cli-auth-api-base-api-base-url = base de la API: { $value0 }
cli-auth-copilot-not-logged-in = copilot: sin sesión iniciada
cli-auth-oidc-device-not-logged-in = oidc-device: sin sesión iniciada
cli-auto-improve-report-machine-readable = { "\u000A" }--- formato legible por máquina ---
cli-backfill-server-profile-name-was-refused = se rechazó el perfil de servidor `{ $value0 }` ({ $value1 })
cli-backfill-ai-memory-backfill-of-session-failed-error = ai-memory: falló la importación del historial de { $value0 }, sesión { $value1 }: { $value2 }
cli-backfill-backfill-failed-to-import-of-selected-session-s = la importación del historial no pudo importar { $value0 } de { $value1 } sesión(es) seleccionada(s)
cli-backup-wrote-backup-to = ✓ copia de seguridad guardada en { $value0 } ({ $value1 })
cli-bootstrap-note-no-git-found-at-bootstrapping-from-readme-docs-rules-only-git-commit-hi = nota: no se encontró .git en { $value0 }; se inicializa solo desde README/documentación/reglas (se omite el historial de commits). Pasá --repo-path o ejecutá `git init` para incluir los commits.
cli-bootstrap-machine-readable-report = { "\u000A" }--- formato legible por máquina ---{ "\u000A" }{ $value0 }
cli-checkpoints-no-wiki-checkpoints-found = no se encontraron checkpoints de la wiki
cli-commit-committed = commit creado: { $value0 }
cli-commit-nothing-to-commit = no hay nada para hacer commit{ $value0 }
cli-compact-compact-rewrites-the-whole-database-under-an-exclusive-lock-every-write-bloc = compact reescribe toda la base de datos con un bloqueo exclusivo: todas las escrituras quedan bloqueadas hasta que termina, y necesita un espacio libre en disco similar al tamaño de la propia base.{ "\u000A" }{ "\u000A" }Revisá primero el espacio recuperable en `ai-memory status` y después ejecutá:{ "\u000A" }{ "\u000A" }  ai-memory compact --confirm
cli-compact-compacted-reclaimed = Compactada: { $value0 } → { $value1 } ({ $value2 } recuperados).
cli-compact-nothing-to-reclaim-the-database-had-no-meaningful-free-page-backlog-this-is = No hay nada para recuperar — la base de datos no tenía un volumen significativo de páginas libres. Es el resultado normal cuando no hubo un borrado grande hace poco.
cli-continue-session-no-managed-checkout-is-linked-for-this-server-yet-launch-one-with-ai-memory = todavía no hay ningún checkout gestionado vinculado a este servidor; iniciá uno primero con `ai-memory show` o `ai-memory run <harness>`
cli-continue-session-skipping-client-registry-has-an-invalid-linked-at-timestamp = se omite { $value0 }: el registro de clientes tiene una marca de tiempo linked_at inválida
cli-continue-session-skipping-label = se omite { $value0 }: { $value1 }
cli-continue-session-continuing-in = continuando { $value0 } en { $value1 }
cli-continue-session-no-linked-checkout-is-still-usable-skipped-pick-one-explicitly-with-ai-memor = ningún checkout vinculado sigue siendo utilizable ({ $value0 } omitidos); elegí uno explícitamente con `ai-memory show`
cli-continue-session-checkout-now-resolves-to = el checkout ahora resuelve a { $value0 }/{ $value1 }. Ejecutá `ai-memory run` en este checkout para volver a vincularlo.
cli-curator-choose-either-dry-run-or-stage-not-both = elegí --dry-run o --stage, no los dos
cli-delete-page-path-was-passed-empty-specify-the-wiki-page-path-to-delete = se pasó --path vacío; indicá la ruta de la página de la wiki que querés eliminar
cli-delete-page-under = { $value0 } { $value1 } en { $value2 }/{ $value3 }
cli-doctor-resolving-the-current-working-directory = resolviendo el directorio de trabajo actual
cli-doctor-invalid-home-route-map-doctor-did-not-query-a-fallback-server-scope = mapa de rutas del directorio personal inválido; doctor no consultó un alcance de servidor alternativo
cli-embed-dry-run-would-embed-would-page-s-skipped-already-up-to-date = simulación: se generarían embeddings de { $value0 } página(s), { $value1 } ya actualizada(s)
cli-export-okf-exported-okf-bundle-to-size-bytes = paquete OKF exportado a { $value0 } ({ $value1 } bytes)
cli-finalize-session-ai-memory-no-home-directory-session-is-finalized-without-its-prompts = ai-memory: no hay directorio personal; la sesión { $value0 } se finaliza sin sus prompts
cli-finalize-session-ai-memory-could-not-replay-the-prompts-of-session-error-finalizing-without-t = ai-memory: no se pudieron reproducir los prompts de la sesión { $value0 } ({ $value1 }); se finaliza sin ellos
cli-handoffs-no-open-handoffs-for-workspace-project = No hay traspasos abiertos para { $value0 }/{ $value1 }.
cli-init-generated-a-root-bearer-token-in-owner-only-the-server-requires-it-on-every = Se generó un token bearer root en { $value0 } (solo accesible para el propietario). El servidor lo exige en todas las rutas salvo /healthz; los hooks, la CLI y `ai-memory mcp-bridge` lo leen desde ahí.
cli-init-generating-auth-token-pepper-e = generando el token_pepper de autenticación: { $value0 }
cli-llm-test-model = --- modelo: { $value0 } ---
cli-llm-test-usage-in-out = --- uso: entrada={ $value0 } salida={ $value1 } ---
cli-llm-test-server-provider-provider-model-latency-ms = --- proveedor del servidor: { $value0 } / { $value1 } ({ $value2 } ms) ---
cli-mcp-bridge-stored-bridge-credential-is-blank-repair-or-remove-it-instead-of-falling-bac = la credencial guardada del puente { $value0 } está vacía; reparala o eliminala en lugar de recurrir a root
cli-merge-project-exactly-one-of-from-or-from-project-id-is-required = se requiere exactamente uno de --from o --from-project-id
cli-merge-project-exactly-one-of-into-or-into-project-id-is-required = se requiere exactamente uno de --into o --into-project-id
cli-merge-project-verb-page-versions-sessions-observations-handoffs-workstreams-page-conflicts = { $value0 } { $value1 } -> { $value2 }: { $value3 } versiones de páginas, { $value4 } sesiones, { $value5 } observaciones, { $value6 } traspasos, { $value7 } workstreams, { $value8 } conflictos de páginas.
cli-merge-project-re-run-the-same-command-with-confirm-to-apply-this-merge = Volvé a ejecutar el mismo comando con --confirm para aplicar esta fusión.
cli-merge-project-warning-merge-committed-but-scope-manifest-refresh-failed-warning = advertencia: la fusión se aplicó, pero falló la actualización del manifiesto de alcance: { $value0 }
cli-merge-project-ai-memory-projects-merged-but-the-client-local-checkout-link-could-not-be-up = ai-memory: los proyectos se fusionaron, pero no se pudo actualizar el vínculo local del checkout ({ $value0 })
cli-message-reading-message-body-from-stdin-e = leyendo el cuerpo del mensaje desde stdin: { $value0 }
cli-message-sent-message-from-from-workspace-from-project-to = Se envió el mensaje { $value0 } de { $value1 }/{ $value2 } a { $value3 }/{ $value4 }.
cli-message-truncated-field = El servidor truncó { $value0 } de { $value1 } a { $value2 } caracteres.
cli-message-no-pending-mailbox-messages-for-workspace-project = No hay mensajes { $value0 } pendientes para { $value1 }/{ $value2 }.
cli-message-pending-mailbox-messages-for-workspace-project-oldest-first = Mensajes { $value0 } pendientes para { $value1 }/{ $value2 } (los más antiguos primero):
cli-message-id = { "    " }id: { $value0 }
cli-message-for-session = { "    " }solo la sesión { $value0 } puede tomarlo
cli-message-for-environment = { "    " }solo el entorno { $value0 } puede tomarlo
cli-message-expires-at = { "    " }vence el { $value0 }
cli-message-body-chars = { "    " }cuerpo: { $value0 } caracteres
cli-message-broadcast = { "    " }difusión: cada sesión puede tomarlo una vez
cli-message-broadcast-claimed = { "    " }difusión: ya lo tomaste
cli-message-server-does-not-filter-claimable-mail = este servidor no admite --claimable-only; actualizalo o listá sin la opción
cli-message-server-does-not-broadcast = este servidor no admite --broadcast y encoló el mensaje { $value0 } como correo común que toma una sola sesión; retiralo con `ai-memory message cancel --id { $value0 }` y actualizá el servidor
cli-message-server-does-not-address-session = este servidor no admite --to-session y encoló el mensaje { $value0 } como correo que cualquier sesión puede tomar; retiralo con `ai-memory message cancel --id { $value0 }` y actualizá el servidor
cli-message-server-does-not-route-environment = este servidor no admite --to-environment y encoló el mensaje { $value0 } como correo que cualquier entorno puede tomar; retiralo con `ai-memory message cancel --id { $value0 }` y actualizá el servidor
cli-message-invalid-expiry = --expires-at debe indicar un instante futuro en RFC 3339 o una fecha en formato AAAA-MM-DD
cli-message-unconfirmed-expiry = el servidor encoló el mensaje { $value0 }, pero no confirmó --expires-at. Puede quedar disponible por tiempo indefinido. Retiralo con `ai-memory message cancel --id { $value0 }` y actualizá el servidor
cli-message-no-pending-messages-in-workspace-project-s-inbox = No hay mensajes pendientes en la bandeja de entrada de { $value0 }/{ $value1 }.
cli-message-message-cancel-requires-exactly-one-of-id-message-id-or-all = message cancel requiere exactamente uno de --id <ID_MENSAJE> o --all
cli-message-cancelled-message-in-workspace-project = { $value1 ->
        [one] Se canceló { $value0 } mensaje
       *[other] Se cancelaron { $value0 } mensajes
    } en { $value2 }/{ $value3 }.
cli-message-purge-none = Ningún mensaje finalizado se tomó ni se canceló hace al menos { $value0 } { $value0 ->
        [one] día
       *[other] días
    }.
cli-message-purge-would-remove = { $value0 ->
        [one] Se eliminaría { $value0 } mensaje finalizado tomado o cancelado
       *[other] Se eliminarían { $value0 } mensajes finalizados tomados o cancelados
    } hace al menos { $value1 } { $value1 ->
        [one] día
       *[other] días
    } (simulación).
cli-message-purge-removed = { $value0 ->
        [one] Se eliminó { $value0 } mensaje finalizado tomado o cancelado
       *[other] Se eliminaron { $value0 } mensajes finalizados tomados o cancelados
    } hace al menos { $value1 } { $value1 ->
        [one] día
       *[other] días
    }.
cli-message-purge-project = { "  " }{ $value0 }/{ $value1 }: { $value2 } eliminados, { $value3 } conservados
cli-message-purge-last-message = { " " }(último mensaje)
cli-message-purge-last-message-note = Un proyecto marcado como "último mensaje" se queda sin mensajes después de esta purga, así que los mensajes ya no lo excluyen de la limpieza programada de proyectos vacíos.
cli-message-purge-confirm-hint = No se borró nada. Ejecutalo de nuevo con --confirm para borrar estos mensajes.
cli-mod-ai-memory-scope-workspace-project-from = ai-memory: alcance { $value0 }/{ $value1 } ({ $value2 } desde { $value3 })
cli-mod-project-candidate-does-not-exist = el proyecto candidato no existe: { $value0 }
cli-mod-could-not-derive-project-name-from = no se pudo derivar el nombre del proyecto a partir de { $value0 }
cli-mod-ai-memory-workspace-declared-workspace-from = ai-memory: espacio de trabajo { $value0 } (tomado de { $value1 })
cli-mod-the-ai-memory-wrapper-at-local-bin-ai-memory-looks-stale-it-didn-t-pass-ai-m = el wrapper `ai-memory` en ~/.local/bin/ai-memory parece desactualizado (no pasó AI_MEMORY_HOST_CWD al contenedor). Sin eso, todos los proyectos terminarían en `default/work`, sin importar desde qué directorio del host lo ejecutaste. Reinstalá el wrapper con checksum verificado desde la última versión publicada en GitHub, como se documenta en README.md,{ "\u000A" }  (o ejecutá `ai-memory upgrade` si tu wrapper actual es lo bastante reciente como para conocer ese comando)
cli-mod-could-not-derive-project-name-from-cwd-pass-project-explicitly = no se pudo derivar el nombre del proyecto a partir del CWD ({ $value0 }); pasá --project explícitamente
cli-move-project-one-of-project-or-project-id-is-required = se requiere --project o --project-id
cli-move-project-move-project-moves-to-workspace-if-the-destination-has-no-same-named-project = move-project mueve { $value0 }/{ $value1 } al espacio de trabajo { $value2 }. Si el destino no tiene un proyecto con el mismo nombre, es un traslado real sin pérdida (se reasigna en el lugar — se conservan sesiones, observaciones e historial). Si ya tiene uno, las páginas se copian y se fusionan, y después el origen se PURGA. Las dos operaciones son irreversibles.{ "\u000A" }Volvé a ejecutar con --confirm para continuar:{ "\u000A" }{ "\u000A" }  { $value3 }
cli-move-project-ai-memory-warning-warning = ai-memory: advertencia: { $value0 }
cli-move-project-ai-memory-project-moved-but-the-client-local-checkout-link-could-not-be-upda = ai-memory: el proyecto se movió, pero no se pudo actualizar el vínculo local del checkout ({ $value0 })
cli-move-project-moved-pages-pages-re-stamped-true-move-sessions-observations-and-history-pre = Se movió { $value0 }/{ $value1 } → { $value2 }/{ $value3 }: { $value4 } páginas reasignadas (traslado real — se conservan sesiones, observaciones e historial).
cli-move-project-moved-pages-pages-copied-merged-into-existing-project-tail = Se movió { $value0 }/{ $value1 } → { $value2 }/{ $value3 }: { $value4 } páginas copiadas (fusionadas en el proyecto existente){ $value5 }.
cli-move-project-warning-skipped-count-page-s-could-not-be-read-from-the-source-and-were-skip = Advertencia: no se pudieron leer { $value0 } página(s) del origen y se omitieron; el origen NO se purgó. Corregilo y volvé a ejecutar.
cli-move-project-path-conflict-s-source-page-kept-under-a-de-duplicated-path-both-versions-pr = { $value0 } conflicto(s) de ruta — la página de origen se conservó con una ruta sin duplicados (se conservan las dos versiones):
cli-move-session-dry-run-nothing-was-written-re-run-with-confirm-to-apply = { "\u000A" }(simulación; no se escribió nada){ "\u000A" }Volvé a ejecutar con --confirm para aplicar:{ "\u000A" }{ "\u000A" }  { $value0 }
cli-pending-writes-no-pending-writes = (no hay escrituras pendientes en { $value0 }/{ $value1 })
cli-pending-writes-body = { "\u000A" }{ $value0 }{ "\u000A" }{ "\u000A" }--- cuerpo ---{ "\u000A" }{ $value1 }
cli-pending-writes-approved = ✓ aprobada { $value0 }
cli-pending-writes-rejected = ✓ rechazada { $value0 }
cli-profile-sets-profile-consume-false-so-this-project-does-not-take-the-profile = { $value0 } define `[profile] consume = false`, así que este proyecto no toma el perfil
cli-profile-workspace-project-sets-profile-consume-false-so-it-does-not-take-the-profile = { $value0 }/{ $value1 } define `[profile] consume = false`, así que no toma el perfil
cli-profile-no-profile-entries-apply-to-workspace-project-nothing-written = Ninguna entrada del perfil se aplica a { $value0 }/{ $value1 }; no se escribió nada.
cli-profile-would-write-to-block = Se escribiría en { $value0 }:{ "\u000A" }{ "\u000A" }{ $value1 }
cli-profile-entr = { $value0 }: { $value1 } ({ $value2 } { $value3 ->
        [one] entrada
       *[other] entradas
    }{ $value4 })
cli-project-init-ai-memory-project-init-needs-an-interactive-terminal = `ai-memory project init` necesita una terminal interactiva
cli-project-registry-ai-memory-could-not-read-the-checkout-binding-error-using-guarded-project-na = ai-memory: no se pudo leer el vínculo del checkout ({ $value0 }); se usa la resolución protegida del nombre del proyecto
cli-project-registry-checkout-identity-changed-while-selecting-the-project-refusing-to-remember-a = la identidad del checkout cambió mientras se elegía el proyecto; no se va a recordar una selección desactualizada
cli-project-registry-checkout-is-not-a-directory = el checkout no es un directorio: { $value0 }
cli-project-registry-client-project-registry-exceeds-max-links-links = el registro de proyectos del cliente supera los { $value0 } vínculos
cli-project-registry-client-project-registry-exceeds-the-byte-limit-keeping-the-previous-registry = el registro de proyectos del cliente supera el límite de bytes; se mantiene el registro anterior
cli-purge-project-purge-project-is-destructive-and-irreversible-re-run-with-confirm-to-proceed = purge-project es destructivo e irreversible.{ "\u000A" }Volvé a ejecutar con --confirm para continuar:{ "\u000A" }{ "\u000A" }  { $value0 }
cli-purge-project-the-following-workstream-segment-directories-are-now-orphaned-under-data-dir = Los siguientes directorios de segmentos de workstreams quedaron huérfanos en <data_dir>/raw/workstreams/ y se pueden eliminar:
cli-purge-project-warning-wiki-file-s-could-not-be-removed-from-disk-db-rows-are-gone = Advertencia: no se pudieron eliminar del disco { $value0 } archivo(s) de la wiki (las filas de la base ya no están).
cli-purge-project-database-compacted-freed-bytes-reclaimed = Base de datos compactada: se recuperaron los bytes liberados.
cli-purge-project-registry-warning = El servidor eliminó el proyecto, pero el cliente no pudo actualizar el registro local de checkouts ({ $value0 }).
cli-purge-project-note-this-was-a-logical-delete-the-project-is-unreachable-through-the-api-an = Nota: fue un borrado lógico. El proyecto ya no es accesible por la API ni por la búsqueda, pero sus bytes siguen en el archivo de la base de datos hasta que se reescriba. Volvé a ejecutar con --compact para recuperarlos (es lento) y consultá docs/lifecycle-ops.md para ver qué garantiza eso y qué no.
cli-purge-session-session-id-session-id-is-not-a-uuid-pass-the-full-sessions-id-value-a-prefix = `--session-id { $value0 }` no es un UUID. Pasá el valor completo de `sessions.id`; un prefijo o un id de workstream no va a coincidir.
cli-purge-session-purge-session-is-destructive-and-irreversible-re-run-with-confirm-to-proceed = purge-session es destructivo e irreversible.{ "\u000A" }Volvé a ejecutar con --confirm para continuar:{ "\u000A" }{ "\u000A" }  ai-memory purge-session --workspace { $value0 } --project { $value1 } --session-id { $value2 } --confirm
cli-purge-session-wiki-pages-removed = Páginas de la wiki eliminadas:
cli-purge-session-warning-wiki-page-file-s-could-not-be-removed-from-disk-db-rows-are-gone = Advertencia: no se pudieron eliminar del disco { $value0 } archivo(s) de páginas de la wiki (las filas de la base ya no están).
cli-purge-session-warning-transcript-files-remain = Advertencia: no se pudieron leer o eliminar { $value0 } archivo(s) de transcripción, que pueden conservar texto de esta sesión:
cli-purge-session-note-this-was-a-logical-delete-the-session-is-unreachable-through-the-api-an = Nota: fue un borrado lógico. La sesión ya no es accesible por la API ni por la búsqueda, pero sus bytes siguen en el archivo de la base de datos hasta que se reescriba. Volvé a ejecutar con --compact para recuperarlos (es lento) y consultá `docs/` para ver qué garantiza eso y qué no.
cli-read-page-path-was-passed-empty-specify-the-wiki-page-path-to-read = se pasó --path vacío; indicá la ruta de la página de la wiki que querés leer
cli-read-page-search-query-was-passed-empty-specify-a-query-or-path-wiki-path = la consulta de búsqueda está vacía; indicá una consulta o --path <ruta-wiki>
cli-read-page-provide-a-query-positional-or-path-wiki-path = indicá una consulta (posicional) o --path <ruta-wiki>
cli-reclaim-ledger-versions-no-superseded-ledger-versions-to-reclaim-nothing-written-by-the-pre-2-1-1-in = No hay versiones reemplazadas del registro de eventos para recuperar. No queda en este almacén nada escrito por el indexador anterior a 2.1.1.
cli-reclaim-ledger-versions-would-delete-rows-superseded-version-s-of-the-hook-event-ledger-across-paths = Se eliminarían { $value0 } versión(es) reemplazada(s) del registro de eventos de hooks en { $value1 } ruta(s) del registro de eventos, con { $value2 } de cuerpo de páginas.
cli-reclaim-ledger-versions-drop-latest-each-ledger-s-live-row-would-go-too = { "  " }--drop-latest: también se eliminaría la fila vigente de cada registro de eventos.
cli-reclaim-ledger-versions-nothing-was-changed-to-apply = No se cambió nada. Para aplicarlo:
cli-reclaim-ledger-versions-deleted-rows-superseded-ledger-version-s-across-paths-ledger-path-s-carrying = Se eliminaron { $value0 } versión(es) reemplazada(s) del registro de eventos en { $value1 } ruta(s) del registro de eventos, con { $value2 } de cuerpo de páginas.
cli-reclaim-ledger-versions-each-ledger-s-live-row-was-dropped-as-well-drop-latest = { "  " }También se eliminó la fila vigente de cada registro de eventos (--drop-latest).
cli-reclaim-ledger-versions-reclaimed = Se recuperaron { $value0 } ({ $value1 } → { $value2 }).
cli-reclaim-ledger-versions-the-bytes-are-free-pages-now-run-ai-memory-compact-confirm-to-return-them-to = Ahora los bytes son páginas libres. Ejecutá `ai-memory compact --confirm` para devolverlos al sistema de archivos.
cli-recovery-ai-memory-recovery-count-hook-event-s-were-dropped-recovery-remains-incomple = ai-memory: recuperación: se descartaron { $value0 } evento(s) de hooks; la recuperación queda incompleta salvo que una transcripción con correlación exacta los reemplace
cli-reindex-refusing-to-reindex-into-a-non-empty-sqlite-store-counts-ai-memory-reindex-r = no se puede reindexar en un almacén SQLite que no está vacío ({ $value0 }). `ai-memory reindex` reconstruye una base derivada limpia a partir de los archivos de la wiki; no repara en el lugar un índice inconsistente. Detené el servidor, hacé una copia de seguridad, mové o eliminá { $value1 } y volvé a ejecutar reindex. El estado que solo vive en la base (sesiones, observaciones, traspasos, usuarios, filas de auditoría, embeddings, contadores de decaimiento) no se reconstruye a partir del markdown.
cli-reindex-reindexed-pages-across-project-s-in-workspace-s-from = se reindexaron { $value0 } páginas en { $value1 } proyecto(s) de { $value2 } espacio(s) de trabajo desde { $value3 }
cli-reindex-skipped-page-s-whose-path-differs-from-an-indexed-page-only-by-case-or-unico = se omitieron { $value0 } página(s) cuya ruta difiere de una página indexada solo en mayúsculas/minúsculas o en la normalización Unicode (no pueden convivir en macOS/Windows); el log indica cada par
cli-rename-project-ai-memory-project-renamed-but-the-client-local-checkout-link-could-not-be-up = ai-memory: el proyecto se renombró, pero no se pudo actualizar el vínculo local del checkout ({ $value0 })
cli-rename-project-renamed-pages-now-under-the-new-name = Se renombró { $value0 }/{ $value1 } → { $value2 }/{ $value3 } ({ $value4 } páginas ahora con el nombre nuevo).
cli-rename-workstream-to-was-passed-empty-specify-the-new-workstream-name = se pasó --to vacío; indicá el nombre nuevo del workstream
cli-rename-workstream-pass-from-name-or-workstream-id-id-to-choose-the-workstream-to-rename = pasá --from NOMBRE o --workstream-id ID para elegir el workstream que querés renombrar
cli-reorg-all-sessions-are-already-in-the-correct-per-cwd-project-nothing-to-do = Todas las sesiones ya están en el proyecto correcto según su cwd; no hay nada que hacer.
cli-reorg-session-s-would-be-moved = Se moverían { $value0 } sesión(es):{ "\u000A" }
cli-reorg-table-header = { $value0 } { $value1 } cwd
cli-reorg-dry-run-omit-dry-run-to-apply = { "\u000A" }(simulación; quitá --dry-run para aplicar)
cli-reorg-reorg-complete = Reorganización completa:
cli-reorg-sessions-moved = { "  " }sesiones movidas:           { $value0 }
cli-reorg-observations-updated = { "  " }observaciones actualizadas: { $value0 }
cli-reorg-pages-graveyarded = { "  " }páginas archivadas:         { $value0 }
cli-reorg-distinct-new-projects = { "  " }proyectos nuevos distintos: { $value0 }
cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-no-local-transcri = ai-memory: repair-backfill-timestamps para { $value0 }/{ $value1 }: ninguna transcripción local tenía una marca de tiempo legible ({ $value2 } sesión(es) revisada(s) localmente, ninguna capturada); no hay nada para enviar.
cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-total-repaired-se = ai-memory: repair-backfill-timestamps para { $value0 }/{ $value1 }: { $value2 } sesión(es) { $value3 }, { $value4 } omitida(s), { $value5 } transcripción(es) local(es) sin marca de tiempo legible.
cli-repair-backfill-timestamps-sent-session-s-across-request-s-of-up-to-max-sessions-per-request-each-one-t = { "  " }se enviaron { $value0 } sesión(es) en { $value1 } solicitud(es) de hasta { $value2 } cada una (una transacción por solicitud).
cli-repair-backfill-timestamps-skipped-reason-count = { "  " }omitidas ({ $value0 }): { $value1 }
cli-repair-backfill-timestamps-dry-run-nothing-was-written-re-run-with-confirm-to-apply-recorded-in-audit-l = { "  " }simulación: no se escribió nada. Volvé a ejecutar con --confirm para aplicar (al aplicarse queda registrado en audit_log, que es lo que permite revertirlo).
cli-reset-would-remove = se eliminaría { $value0 }
cli-reset-dry-run-pass-confirm-to-wipe = (simulación; pasá --confirm para borrar todo)
cli-restore-source-tarball-not-found = no se encontró el tarball de origen { $value0 }
cli-restore-restored = restaurado { $value0 } -> { $value1 }
cli-restore-restored-the-backup-s-config-toml = se restauró el config.toml de la copia de seguridad
cli-restore-reading-backup-config = leyendo el config.toml de la copia de seguridad
cli-restore-backup-config-invalid-toml = el config.toml de la copia de seguridad no es TOML válido; no se modificaron los datos actuales
cli-restore-kept-the-live-config-toml-the-backup-s-copy-is-at-a-config-can-run-commands = se mantuvo el config.toml actual; la copia de la copia de seguridad está en { $value0 }. Una configuración puede ejecutar comandos y redirigir datos: revisala antes de adoptarla o volvé a ejecutar con --with-config para restaurarla en el lugar.
cli-restore-page-path-was-passed-empty-specify-the-wiki-page-path-to-restore = se pasó --path vacío; indicá la ruta de la página de la wiki que querés restaurar
cli-restore-page-restored-under-from-page-id = se restauró { $value0 } en { $value1 }/{ $value2 } desde { $value3 } (page_id={ $value4 })
cli-restore-page-pre-restore-checkpoint-pre = checkpoint previo a la restauración: { $value0 }
cli-restore-page-restore-checkpoint-cp = checkpoint de la restauración: { $value0 }
cli-resume-ai-memory-resume-needs-a-terminal-use-ai-memory-workstreams-to-list-a-checko = `ai-memory resume` necesita una terminal; usá `ai-memory workstreams` para listar un checkout en scripts
cli-resume-resuming-workstream-with-harness-in-at = retomando el workstream '{ $value0 }' con el cliente de agente '{ $value1 }' en { $value2 } ({ $value3 })
cli-resume-current-checkout-belongs-to-not-workspace = el checkout actual pertenece a { $value0 }, no al espacio de trabajo '{ $value1 }'
cli-resume-no-managed-workstreams-for-the-current-checkout-launch-one-here-with-ai-memo = no hay workstreams gestionados para el checkout actual ({ $value0 }); iniciá uno acá primero con `ai-memory run <harness>`
cli-resume-skipping-current-checkout = se omite el checkout actual: { $value0 }
cli-resume-skipping-could-not-list-managed-workstreams = se omite { $value0 }: no se pudieron listar los workstreams gestionados ({ $value1 })
cli-resume-no-managed-workstreams-are-available-detail-launch-one-with-ai-memory-run-ha = no hay workstreams gestionados disponibles ({ $value0 }); iniciá uno primero con `ai-memory run <harness>`
cli-service-host-service-host-is-the-windows-logon-entry-s-launcher-on-this-platform-ai-memor = `service-host` es el lanzador de la entrada de inicio de sesión de Windows; en esta plataforma, `ai-memory setup` instala en su lugar una unidad de usuario de systemd o un LaunchAgent
cli-setup-init = { "\u000A" }== inicialización
cli-setup-config = configuración: { $value0 } { $value1 }
cli-setup-service = { "\u000A" }== servicio
cli-setup-service-reason = servicio: { $value0 }
cli-setup-service-2 = servicio: { $value0 } { $value1 }
cli-setup-self-check = { "\u000A" }== autoverificación
cli-setup-auth-none-loopback-run-ai-memory-auth-enable-to-require-a-bearer-token = autenticación: ninguna (loopback); ejecutá `ai-memory auth enable` para exigir un token bearer
cli-setup-auth-bearer-token-owner-only-file-never-printed = autenticación: token bearer (archivo solo accesible para el propietario; nunca se muestra)
cli-setup-problem-problem = problema: { $value0 }
cli-setup-setup-finished-with-problem-s-fix-them-and-re-run-ai-memory-setup = la configuración inicial terminó con { $value0 } problema(s); corregilos y volvé a ejecutar `ai-memory setup`
cli-setup-plugin-is-enabled-leaving-the-settings-file-hooks-mcp-entry-and-skills-alone = plugin: { $value0 } está activado; no se tocan los hooks del archivo de configuración, la entrada MCP ni las skills (ejecutá `ai-memory install-hooks --agent { $value1 } --apply` para agregarlos igual)
cli-setup-mcp-keeping-the-existing-session-aware-entry = mcp: se mantiene la entrada existente con soporte de sesiones
cli-setup-healthz-ok-healthz = healthz: ok ({ $value0 })
cli-setup-memory-status-ok = memory_status: ok
cli-setup-memory-status-reported-an-error = memory_status informó un error
cli-setup-agent-setup-agent-agent-opencode-requires-opencode-dialect-v1-v2-because-a-contain = setup-agent --agent opencode requiere --opencode-dialect v1|v2 porque un contenedor no puede inspeccionar el ejecutable del host
cli-setup-agent-opencode-dialect-cannot-be-combined-with-the-force-v2-opencode2-compatibilit = --opencode-dialect no se puede combinar con el alias de compatibilidad opencode2, que fuerza V2
cli-setup-agent-opencode-dialect-is-valid-only-with-agent-opencode-not = --opencode-dialect solo es válido con --agent opencode, no con { $value0 }
cli-setup-agent-cline-discovers-generated-hook-files-in-the-host-user-s-hook-directory-run-a = Cline detecta los archivos de hooks generados en el directorio de hooks del usuario del host; ejecutá `ai-memory install-hooks --agent cline --apply` en ese host
cli-setup-agent-internal-generated-integration-should-have-returned-before-staging-hooks = interno: la integración generada debería haber terminado antes de preparar los hooks
cli-setup-agent-ai-memory-setup-agent-emits-shell-powershell-hook-bundles-for-agent-sub-thes = [ai-memory] setup-agent genera paquetes de hooks shell/PowerShell para { $value0 }; estos paquetes remotos/de compatibilidad no aplican la capacidad de política de captura v1. Si necesitás aplicar la política, instalá hooks nativos locales.
cli-setup-agent-empty-hook-bundle = No se encontraron scripts de hooks en { $value0 }. Revisá el paquete o pasá --source <dir>.
cli-setup-agent-extracted-copied-hook-script-s-from-to = ✓ Se extrajeron { $value0 } script(s) de hooks de { $value1 } a { $value2 }
cli-setup-agent-internal-generated-integration-should-have-returned-before-emitting-staged-h = interno: la integración generada debería haber terminado antes de emitir los hooks preparados
cli-setup-agent-label-uses-a-typescript-extension-plugin-not-extracted-shell-scripts = # { $value0 } usa una extensión/plugin de TypeScript, no scripts de shell extraídos.
cli-setup-agent-capture-policy-capability-v1-requires-a-freshly-generated-integration-re-run = # La capacidad de política de captura v1 requiere una integración recién generada; volvé a ejecutar --apply después de cada actualización.
cli-setup-agent-legacy-shell-powershell-and-remote-only-paths-are-unsupported-compatibility = # Las rutas heredadas de shell/PowerShell y las solo remotas son modos de compatibilidad sin soporte.
cli-setup-agent-install-it-directly-instead = # En su lugar, instalalo directamente:
cli-setup-agent-server-url = { "  " }--server-url { $value0 } \
cli-setup-agent-auth-token-token = { "  " }--auth-token <token>
cli-setup-agent-server-url-2 = { "  " }--server-url { $value0 }
cli-setup-agent-add-auth-token-token-if-the-server-requires-bearer-auth = { "  " }# agregá --auth-token <token> si el servidor exige autenticación bearer
cli-setup-agent-mcp-tools-come-through-the-same-generated-pi-bridge-extension-no-native-mcp = Las herramientas MCP llegan a través de la misma extensión puente de Pi generada; no se escribe ningún mcp.json nativo.
cli-setup-agent-also-run-ai-memory-install-mcp-client-mcp-client-to-wire-mcp-separately = Ejecutá también `ai-memory install-mcp --client { $value0 }` para conectar MCP por separado.
cli-show-json-only-lists-launch-options-do-not-combine-it-with-launch-arguments = --json solo lista las opciones de inicio; no lo combines con argumentos de inicio
cli-show-ai-memory-show-needs-a-terminal-use-ai-memory-show-json-to-list-choices-in-s = `ai-memory show` necesita una terminal; usá `ai-memory show --json` para listar las opciones en scripts
cli-show-no-supported-managed-harness-was-found-in-path-looked-for = no se encontró en el PATH ningún cliente de agente gestionado compatible (se buscó: { $value0 })
cli-show-ai-memory-server-project-listing-unavailable-using-client-local-links-and-sc = ai-memory: la lista de proyectos del servidor no está disponible ({ $value0 }); se usan los vínculos locales del cliente y los resultados del escaneo
cli-show-ai-memory-client-project-registry-unavailable-using-scan-results = ai-memory: el registro de proyectos del cliente no está disponible ({ $value0 }); se usan los resultados del escaneo
cli-show-ai-memory-ignored-stale-client-project-link = ai-memory: se ignoró un vínculo de proyecto desactualizado del cliente { $value0 }/{ $value1 } ({ $value2 })
cli-show-ai-memory-ignored-additional-stale-client-project-links = ai-memory: se ignoraron otros { $value0 } vínculos de proyecto desactualizados del cliente
cli-show-checkout-scope-changed-after-it-was-listed-expected-found-rerun-ai-memory-sh = el alcance del checkout cambió después de listarse: se esperaba { $value0 }/{ $value1 } y se encontró { $value2 }/{ $value3 }; volvé a ejecutar `ai-memory show`
cli-show-renamed-checkout-needs-the-server = { $value0 }/{ $value1 } se selecciona por su ID de proyecto porque el marcador del checkout todavía dice { $value2 }. Igual que `ai-memory run` en ese checkout, un inicio seleccionado por ID necesita el servidor disponible; inicialo y volvé a intentar.
cli-uninstall-would-run-program = se ejecutaría `{ $value0 } { $value1 }`
cli-uninstall-note-run-ai-memory-uninstall-only-hooks-apply-inside-every-other-checkout-th = nota: ejecutá `ai-memory uninstall --only hooks --apply` dentro de cada uno de los demás checkouts que usaron `install-hooks --scope project`; su .claude/settings.local.json sigue llamando a este binario y a este directorio de datos.
cli-uninstall-would-purge = se purgaría { $value0 }
cli-uninstall-dry-run-pass-apply-to-remove = (simulación; pasá --apply para eliminar)
cli-uninstall-proceed-with-removal-y-n = ¿Continuar con la eliminación? [s/N]{ " " }
cli-uninstall-aborted = cancelado.
cli-uninstall-purged = ✓ purgado { $value0 }
cli-upgrade-upgraded-to-tag = ✓ actualizado a { $value0 }
cli-upgrade-no-staged-hook-scripts-found-at = → no se encontraron scripts de hooks preparados en { $value0 }
cli-upgrade-nothing-to-refresh-install-hooks-hasn-t-been-run-with-apply-yet = { "  " }(no hay nada para actualizar — todavía no se ejecutó install-hooks con --apply)
cli-upgrade-no-staged-agent-dirs-found-under = → no se encontraron directorios de agentes preparados en { $value0 }
cli-upgrade-skipping-generated-name-integration-err = { "  " }(se omite la integración generada de { $value0 } — { $value1 })
cli-upgrade-refreshing-generated-name-integration = → actualizando la integración generada de { $value0 }
cli-upgrade-skipped-err-re-run-ai-memory-install-hooks-agent-name-apply = { "      " }(omitido — { $value0 }; volvé a ejecutar `ai-memory install-hooks --agent { $value1 } --apply`)
cli-upgrade-updating-the-ai-memory-claude-code-plugin = → actualizando el plugin de ai-memory para Claude Code
cli-upgrade-the-ai-memory-codex-plugin-is-installed-run-codex-plugin-marketplace-upgrade = → el plugin de ai-memory para Codex está instalado: ejecutá `codex plugin marketplace upgrade ai-memory` y `codex plugin add { $value0 }` para actualizarlo
cli-upgrade-refreshing-staged-hook-scripts-for = → actualizando los scripts de hooks preparados para: { $value0 }
cli-upgrade-claude-connection-not-recovered = Se mantuvo la configuración de hooks de Claude Code porque no se pudo recuperar un único endpoint nativo sin credenciales incrustadas. Volvé a ejecutar ai-memory install-hooks --agent claude-code --apply con las opciones de conexión originales.
cli-upgrade-no-ai-memory-hooks-in-skipping-the-user-level-re-apply-the-staged-scripts-ar = { "    " }(no hay hooks de ai-memory en { $value0 } — se omite la reaplicación a nivel de usuario; los scripts preparados se actualizan, pero los archivos `--scope project` no se reescriben: volvé a ejecutar `ai-memory install-hooks --agent { $value1 } --scope project --apply` en cada uno de esos checkouts para tomar los cambios en los comandos de los hooks)
cli-upgrade-restaged = { "    " }preparado de nuevo { $value0 }
cli-upgrade-skipped-err-re-run-ai-memory-install-hooks-agent-name-scope-project-apply-in = { "      " }(omitido — { $value0 }; volvé a ejecutar `ai-memory install-hooks --agent { $value1 } --scope project --apply` en cada checkout)
cli-upgrade-skipped-err-re-run-with-the-same-server-url-auth-token-used-originally = { "      " }(omitido — { $value0 }; volvé a ejecutar con los mismos --server-url / --auth-token que usaste originalmente)
cli-upgrade-note-ai-memory-server-url-looks-remote-this-upgrade-refreshed-only-the-local = nota: AI_MEMORY_SERVER_URL={ $value0 } parece remoto — esta actualización solo actualizó el binario y los hooks locales; volvé a desplegar el servidor remoto por separado
cli-workstream-search-no-matching-managed-workstream-events = No hay eventos de workstreams gestionados que coincidan.
cli-workstream-search-ignored-cursor = El servidor devolvió eventos con una secuencia igual o posterior a la indicada por --before-sequence. Actualizá el servidor para paginar los eventos anteriores.
cli-workstream-search-event = ## Evento { $value0 } | { $value1 } | { $value2 }
cli-workstream-search-source-record = Registro de origen: { $value0 }
cli-workstream-search-provenance = Procedencia: { $value0 }
cli-workstreams-warning-the-ai-memory-server-ignored-workstream-pagination-showing-its-first = advertencia: el servidor de ai-memory ignoró la paginación de workstreams; se muestran sus primeros { $value0 } workstreams. Actualizá el servidor para listarlos todos.
cli-write-page-path-was-passed-empty-specify-the-wiki-page-path-to-write = se pasó --path vacío; indicá la ruta de la página de la wiki que querés escribir
cli-write-page-wrote-page-id-under = ✓ se escribió { $value0 } (page_id={ $value1 }) en { $value2 }/{ $value3 }
cli-write-page-allow-text-kept = mantenido sin ocultar por --allow-text: { $value0 } ×{ $value1 }
cli-write-page-allow-text-not-applied = advertencia: el servidor no aplicó --allow-text (es anterior a la opción), así que esta página se ocultó como siempre
cli-install-hooks-scope-project-is-only-supported-for-agent-claude-code-ai-memory-writes-no-pr = `--scope project` solo se admite con `--agent claude-code` y `--agent cline`; ai-memory no escribe ningún archivo de hooks local del proyecto para { $value0 }
cli-install-hooks-ai-memory-warning-could-not-persist-the-hook-auth-token-under-e-the-token-co = [ai-memory] advertencia: no se pudo guardar el token de autenticación de los hooks en { $value0 } ({ $value1 }). El token sale de [auth].bearer_token_file y nunca se incrusta en la configuración de un agente, así que estos hooks no se van a autenticar hasta que el directorio de datos tenga permiso de escritura y se vuelva a ejecutar `install-hooks --apply`.
cli-install-hooks-ai-memory-warning-could-not-persist-the-hook-auth-token-under-e-embedding-it = [ai-memory] advertencia: no se pudo guardar el token de autenticación de los hooks en { $value0 } ({ $value1 }); se incrusta en la configuración de hooks generada para que la captura siga funcionando. En ese caso, el token se puede leer en ese archivo / en los argumentos del proceso. Para evitarlo (recomendado), instalá con un directorio de datos del host con permiso de escritura — por ejemplo, `AI_MEMORY_DATA_DIR=$HOME/.local/share/ai-memory` para el wrapper de Docker — o con un binario nativo de `ai-memory`.
cli-install-hooks-ai-memory-hooks-installing-for-user-user = [ai-memory] instalando hooks para el usuario: { $value0 }
cli-install-hooks-ai-memory-capture-policy-capability-v1-enforced-by-this-selected-integration = [ai-memory] la integración seleccionada aplica la capacidad de política de captura v1; volvé a ejecutar --apply para actualizar las instalaciones existentes.
cli-install-hooks-ai-memory-selected-shell-powershell-compatibility-path-does-not-enforce-capt = [ai-memory] la ruta de compatibilidad shell/PowerShell seleccionada no aplica la política de captura v1; usá una plataforma nativa o una integración generada.
cli-install-hooks-capture-assistant-requires-agent-claude-code-codex-or-opencode2-on-a-native = --capture-assistant requiere --agent claude-code, codex, opencode2, antigravity-cli, junie, omp o pi en una plataforma de hooks nativa (PosixNative/WindowsNative). La selección actual usa los scripts alternativos u otro agente, donde la opción no puede tener efecto. Quitá --capture-assistant o pasá a una instalación nativa compatible.
cli-install-hooks-no-capture-prompts-and-capture-prompts-require-agent-claude-code-other-agent = --no-capture-prompts y --capture-prompts requieren --agent claude-code. Otros agentes pueden usar su hook de prompt para entregar el contexto del traspaso, así que quitarlo podría romper la continuidad entre agentes.
cli-install-hooks-claude-interrupt-skipped = [ai-memory] nota: Claude Code { $value0 } no conoce el evento de hook Interrupt (agregado en 2.1.335), así que quedó afuera. Volvé a ejecutar este comando después de actualizar Claude Code para agregarlo.
cli-install-hooks-capture-mode-capture-mode = modo de captura: { $value0 }
cli-install-hooks-repositories-without-a-ai-memory-toml-marker-emit-no-lifecycle-events = { "  " }los repositorios sin marcador .ai-memory.toml no emiten eventos de ciclo de vida
cli-install-hooks-warning-this-install-uses-script-hooks-which-post-directly-and-cannot-enforc = { "  " }ADVERTENCIA: esta instalación usa hooks de script, que hacen POST directamente y no pueden aplicar el modo. La lista de permitidos se guarda, pero NO está vigente acá.
cli-api-key-creating-api-credential = creando la credencial de API
cli-api-key-listing-api-credentials = listando las credenciales de API
cli-api-key-no-api-credentials = (no hay credenciales de API)
cli-api-key-renaming-api-credential = renombrando la credencial de API
cli-api-key-renamed-api-key = ✓ se renombró la clave de API '{ $value0 }' a '{ $value1 }'
cli-api-key-rotating-api-credential = rotando la credencial de API
cli-api-key-revoking-api-credential = revocando la credencial de API
cli-api-key-revoked-api-key = ✓ se revocó la clave de API '{ $value0 }'
cli-api-key-verb-api-key-store-this-token-now-it-will-not-be-shown-again = ✓ clave de API '{ $value1 }' ({ $value2 }): { $value0 }{ "\u000A" }{ "\u000A" }Guardá este token ahora — NO se va a volver a mostrar.
cli-api-key-token-not-delivered = El servidor emitió un token para la clave de API '{ $value0 }', pero stdout se cerró antes de escribirlo. Ejecutá `ai-memory api-key rotate { $value0 }` para obtener uno nuevo.
cli-api-key-token-write-failed = El servidor emitió un token para la clave de API '{ $value0 }', pero falló la escritura en stdout. Ejecutá `ai-memory api-key rotate { $value0 }` para obtener uno nuevo.
cli-auth-issuer-is-required-for-auth-login-oidc-device = --issuer es obligatorio para `auth login oidc-device`
cli-auth-client-id-is-required-for-auth-login-oidc-device = --client-id es obligatorio para `auth login oidc-device`
cli-auth-enable-auth-already-required-by-ai-memory-auth-token-or-auth-bearer-token-nothing-c = autenticación: ya la exige AI_MEMORY_AUTH_TOKEN o [auth].bearer_token; no se cambió nada.
cli-auth-enable-auth-bearer-token-at-owner-only = autenticación: token bearer { $value0 } en { $value1 } (solo accesible para el propietario)
cli-auth-enable-hooks-given-the-token-through-the-hook-credential-files = hooks: reciben el token a través de los archivos de credenciales de hooks
cli-auth-enable-hooks-already-use-the-token = hooks: ya usan el token
cli-auth-enable-hooks-another-credential-is-stored-for-them-and-was-kept-re-run-ai-memory-in = hooks: tienen otra credencial guardada y se mantuvo; volvé a ejecutar `ai-memory install-hooks --agent <agent> --apply` para pasarlos a este token
cli-auth-enable-mcp-client-re-registered-in-so-it-reads-the-token-without-holding-it = mcp { $value0 }: se volvió a registrar en { $value1 } para que lea el token sin guardarlo
cli-auth-enable-mcp-client-targets-url-another-server-left-unchanged = mcp { $value0 }: apunta a { $value1 }, otro servidor; se dejó sin cambios
cli-auth-enable-mcp-client-needs-a-manual-change-reason = mcp { $value0 }: necesita un cambio manual: { $value1 }
cli-auth-enable-restart-the-ai-memory-server-for-it-to-require-the-token = Reiniciá el servidor de ai-memory para que empiece a exigir el token.
cli-auto-improve-staged-auto-improve-run-for-manual-approval = Ejecución de automejora { $value0 } preparada para aprobación manual
cli-auto-improve-auto-approved-auto-improve-run = Ejecución de automejora { $value0 } aprobada automáticamente
cli-auto-improve-approval-policy = Política de aprobación: { $value0 }
cli-auto-improve-page = { "  " }- { $value0 } [{ $value1 }] página { $value2 } ({ $value3 })
cli-auto-improve-report-auto-improve-telemetry-for-project = { "\u000A" }Telemetría de automejora de { $value0 }{ "\u000A" }
cli-auto-improve-report-summary = Resumen: { $value0 }
cli-auto-improve-report-terminal-denominator = Denominador de estados finales: { $value0 }
cli-auto-improve-report-rates-approved-1-rejected-1-conflict-1-failed-1 = Tasas: aprobadas { $value0 }%, rechazadas { $value1 }%, en conflicto { $value2 }%, fallidas { $value3 }%
cli-auto-improve-report-runs-with-learning-proposals = Ejecuciones: { $value0 } ({ $value1 } con propuestas de aprendizaje)
cli-auto-improve-report-top-targets = Destinos principales:
cli-auto-improve-report-findings = Hallazgos: { $value0 }
cli-auto-improve-report-more = { "  " }... { $value0 } más
cli-backfill-locating-the-local-harness-session-stores = buscando los almacenes locales de sesiones de los clientes de agente
cli-backfill-ai-memory-session-skipped-skipped-oversized-transcript-record-s-the-rest-was = ai-memory: { $value0 }, sesión { $value1 }: se omitieron { $value2 } registro(s) de transcripción demasiado grande(s); el resto se importó
cli-backfill-session-stopped-at-the-page-limit = ai-memory: { $value0 }, sesión { $value1 }: se importaron { $value2 } evento(s) y se frenó en el límite de backfill de { $value3 } páginas; los eventos posteriores no se importaron
cli-backfill-session-stopped-at-the-event-limit = ai-memory: { $value0 }, sesión { $value1 }: se importaron { $value2 } evento(s) y se frenó en el límite de backfill de { $value3 } eventos; los eventos posteriores no se importaron
cli-backfill-session-stopped-at-the-byte-limit = ai-memory: { $value0 }, sesión { $value1 }: se importaron { $value2 } evento(s) y se frenó en el límite de backfill de { $value3 } bytes; los eventos posteriores no se importaron
cli-backfill-ai-memory-capture-mode-is-allowlist-and-this-checkout-has-no-ai-memory-toml = ai-memory: el modo de captura es allowlist y este checkout no tiene un marcador .ai-memory.toml que lo habilite (o el marcador no se puede leer) — no hay nada que importar para { $value0 }/{ $value1 }.
cli-backfill-ai-memory-already-has-captured-sessions-nothing-to-backfill-use-force-to-imp = ai-memory: { $value0 }/{ $value1 } ya tiene sesiones capturadas — no hay nada que importar (usá --force para importar igual).
cli-backfill-ai-memory-would-import-local-session-s-into-dry-run = ai-memory: se importarían { $value0 } sesión(es) local(es) en { $value1 }/{ $value2 } (simulación).
cli-backfill-ai-memory-no-local-session-history-found-to-backfill-for = ai-memory: no se encontró historial local de sesiones para importar en { $value0 }/{ $value1 }.
cli-backup-requesting-backup-from-server = pidiendo la copia de seguridad al servidor
cli-archive-download-reading-signature = leyendo la firma del archivo descargado
cli-archive-download-not-gzip = la respuesta del servidor no empieza con una firma gzip
cli-archive-download-corrupt-gzip = el archivo descargado no es un archivo tar válido comprimido con gzip. El destino se mantuvo sin cambios
cli-backup-agents-locating-user-home-directory = buscando el directorio personal del usuario
cli-backup-agents-locating-current-working-directory = buscando el directorio de trabajo actual
cli-backup-agents-no-ai-agent-assets-detected-for-backup = No se detectaron recursos de agentes de IA para la copia de seguridad.
cli-backup-agents-reopening-temporary-agent-archive = reabriendo el archivo temporal de agentes
cli-backup-agents-syncing-temporary-agent-archive = sincronizando el archivo temporal de agentes
cli-backup-agents-backed-up-agent-assets-to = ✓ Copia de seguridad de { $value0 } recursos de agentes guardada en { $value1 } ({ $value2 })
cli-backup-agents-warning-secrets-were-included-without-sanitization-archive-mode-is-0600-on-u = ⚠️  Advertencia: se incluyeron secretos sin sanitizar. El modo del archivo es 0600 en Unix; protegé el archivo en las demás plataformas.
cli-backup-agents-found-assets-across-ai-agents-dry-run = Se encontraron { $value0 } recursos entre los agentes de IA (simulación):
cli-bootstrap-getting-cwd-for-bootstrap-no-git-repo-falling-back-to = obteniendo el CWD para la inicialización (no hay repositorio git, se usa . como alternativa)
cli-bootstrap-kind-complete-for-workspace-project = { "\u000A" }{ $value0 } completo para { $value1 }/{ $value2 }{ "\u000A" }
cli-bootstrap-sources-loaded-into-the-llm = Fuentes cargadas en el LLM:
cli-bootstrap-git-commit-summar = { "  " }- { $value0 } { $value1 ->
        [one] resumen de commit de git
       *[other] resúmenes de commits de git
    }
cli-bootstrap-readme = { "  " }- README
cli-bootstrap-doc-file-under-docs = { "  " }- { $value0 } { $value1 ->
        [one] archivo de documentación
       *[other] archivos de documentación
    } (en docs/)
cli-bootstrap-rust-module-header = { "  " }- { $value0 } { $value1 ->
        [one] encabezado de módulo Rust
       *[other] encabezados de módulos Rust
    }
cli-bootstrap-project-rules-file-claude-md-agents-md = { "  " }- { $value0 } { $value1 ->
        [one] archivo de reglas del proyecto
       *[other] archivos de reglas del proyecto
    } (CLAUDE.md / AGENTS.md / ...)
cli-bootstrap-input-tokens-estimated = { "  " }-> ~{ $value0 } tokens de entrada estimados{ $value1 }
cli-bootstrap-sequential-llm-chunk = { "  " }-> { $value0 } { $value1 ->
        [one] bloque secuencial del LLM
       *[other] bloques secuenciales del LLM
    }
cli-bootstrap-dry-run-no-llm-call-no-pages-written = { "\u000A" }(simulación -- sin llamadas al LLM, no se escribieron páginas)
cli-bootstrap-generated-wiki-page = { "\u000A" }{ $value1 ->
        [one] Se generó { $value0 } página de la wiki
       *[other] Se generaron { $value0 } páginas de la wiki
    }:
cli-bootstrap-rationale = { "\u000A" }Justificación: { $value0 }
cli-bootstrap-what-ai-memory-knows-now-only-the-sources-listed-above-not-every-file-in-you = { "\u000A" }Lo que ai-memory sabe ahora{ "\u000A" }  Solo las fuentes listadas arriba. NO todos los archivos de tu proyecto,{ "\u000A" }  NO todos los commits desde el inicio, NO el comportamiento en ejecución{ "\u000A" }  ni los logs de pruebas. A medida que uses Claude Code (u otro agente MCP),{ "\u000A" }  los hooks de ciclo de vida van a capturar automáticamente tu flujo de trabajo real,{ "\u000A" }  y la consolidación va a ir refinando la wiki con el tiempo.
cli-curator-curator-dry-run-for-project = { "\u000A" }Simulación del curador para { $value0 }{ "\u000A" }
cli-delete-page-deleting-page-via-server = eliminando la página a través del servidor
cli-doctor-machine-identity-is-unavailable-showing-capture-coverage-only = La identidad de la máquina no está disponible; se muestra solo la cobertura de captura.
cli-doctor-muse-hooks-mcp-entry = { "  " }muse: { $value0 } (hooks { $value1 }, entrada MCP { $value2 }){ "\u000A" }
cli-doctor-has-both-mcpservers-and-mcp-servers-so-muse-ignores-every-mcp-server-move-th = ⚠ { $value0 } tiene `mcpServers` y `mcp_servers` a la vez, así que Muse ignora todos los servidores MCP. Mové los servidores a uno de los dos mapas.{ "\u000A" }
cli-doctor-has-no-schema-version-so-every-muse-command-fails-at-startup-add-schema-vers = ⚠ { $value0 } no tiene "schema_version", así que todos los comandos de muse fallan al iniciar. Agregá "schema_version": 1.{ "\u000A" }
cli-doctor-plugin-plugin-id-for-agent = { "  " }plugin: { $value0 } { $value1 } para { $value2 } ({ $value3 }){ "\u000A" }
cli-doctor-the-agent-plugin-is-version-but-this-binary-is-run-ai-memory-upgrade-it-upda = ⚠ El plugin de { $value0 } está en la versión { $value1 }, pero este binario es { $value2 }. Ejecutá `ai-memory upgrade` (también actualiza el plugin de Claude Code) o actualizá el plugin en { $value3 }.{ "\u000A" }
cli-doctor-agent-also-has-ai-memory-settings-file-hooks-in-consequence-keep-one-remove = ⚠ { $value0 } también tiene hooks de ai-memory en el archivo de configuración { $value1 }. { $value2 }. Dejá solo uno: quitá las entradas de ai-memory de ese archivo o ejecutá `{ $value3 }`.{ "\u000A" }
cli-doctor-the-ai-memory-routing-skills-are-installed-in-as-well-as-in-the-plugin-so-ag = ⚠ Las skills de enrutamiento de ai-memory están instaladas en { $value0 } y también en el plugin, así que { $value1 } carga las dos copias. Dejá solo una: `ai-memory uninstall --only skills --apply` elimina las instaladas.{ "\u000A" }
cli-doctor-an-ai-memory-mcp-server-is-registered-in-as-well-as-by-the-plugin-so-agent-l = ⚠ Hay un servidor MCP de ai-memory registrado en { $value0 } y también por el plugin, así que { $value1 } lista dos veces las herramientas de memoria. Dejá solo uno.{ "\u000A" }
cli-doctor-setting-is-set-in-your-claude-code-settings-the-plugin-s-hooks-do-not-run-an = ⚠ { $value0 } está definido en tu configuración de Claude Code: los hooks del plugin no se ejecutan y las sesiones no se capturan.{ "\u000A" }
cli-doctor-codex-skips-of-the-plugin-s-hooks-untrusted-or-modified-open-codex-run-hooks = ⚠ Codex omite { $value0 } de los hooks del plugin (no confiables o modificados). Abrí Codex, ejecutá /hooks y marcalos como confiables; hasta entonces, las sesiones de Codex no se capturan.{ "\u000A" }
cli-doctor-the-server-at-did-not-answer-hook-events-are-being-spooled-locally = ⚠ El servidor en { $value0 } no respondió. Los eventos de hooks se están guardando en el spool local.{ "\u000A" }
cli-doctor-the-hook-spool-is-full-events-oldest-newly-captured-events-are-dropped-until = ⚠ El spool de hooks está lleno ({ $value0 } eventos, el más antiguo de { $value1 }): los eventos capturados nuevos se descartan hasta que haya espacio.{ "\u000A" }
cli-doctor-hook-spool-event-s-waiting-for-the-server-oldest = { "  " }spool de hooks: { $value0 } evento(s) esperando al servidor (el más antiguo de { $value1 }).{ "\u000A" }
cli-doctor-shared-data-dir = ⚠ { $path } tiene permiso de escritura para otras cuentas (modo { $mode }): otra cuenta local puede reemplazar el spool de hooks que contiene y leer el token bearer que llevan sus entradas.{ "\u000A" }
cli-doctor-codex-skips-ai-memory-hook-s-codex-runs-a-hook-only-after-you-trust-it-and-a = ⚠ Codex omite { $value0 } hook(s) de ai-memory: { $value1 }. Codex ejecuta un hook solo después de que lo marcás como confiable, y de nuevo cada vez que cambia su comando. Abrí Codex, ejecutá /hooks y marcalos como confiables; hasta entonces, las sesiones de Codex no se capturan.{ "\u000A" }
cli-doctor-project-coordinate-requested-current = { "  " }coordenada del proyecto: { $value0 } (pedida { $value1 }, actual { $value2 })
cli-doctor-collision-reason = { "    " }colisión: { $value0 }
cli-doctor-project-coordinate-unavailable = { "  " }coordenada del proyecto: no disponible ({ $value0 })
cli-doctor-local-scope-marker = { "    " }local: alcance { $value0 }, marcador { $value1 }
cli-doctor-repository-source-source-style = { "    " }repositorio: origen { $value0 }, estilo { $value1 }
cli-doctor-canonical-candidate-canonical = { "    " }candidato canónico: { $value0 }
cli-doctor-legacy-candidate-legacy = { "    " }candidato heredado: { $value0 }
cli-doctor-marker-diagnostic-message = { "    " }diagnóstico del marcador: { $value0 }
cli-export-okf-requesting-okf-bundle-from-server = pidiendo el paquete OKF al servidor
cli-finalize-session-no-open-sessions-matched = Ninguna sesión abierta de { $value0 } coincide con { $value1 }/{ $value2 }
cli-finalize-session-finalized-session-s-for = Se finalizaron { $value0 } sesión(es) de { $value1 } para { $value2 }/{ $value3 }
cli-grant-no-grants = (no hay permisos otorgados)
cli-grant-open-projects-admit-every-user-regardless-a-restricted-project-with-no-grant = Los proyectos abiertos admiten a todos los usuarios igual; un proyecto restringido sin permisos otorgados admite solo a root.
cli-grant-listing-grants = listando los permisos otorgados
cli-grant-who-already-holds-on-project-nothing-changed = { $value0 } ya tiene { $value1 } en { $value2 }; no se cambió nada.
cli-grant-who-previous-on-project = { $value0 }: { $value1 } -> { $value2 } en { $value3 }.
cli-grant-who-now-holds-on-project = { $value0 } ahora tiene { $value1 } en { $value2 }.
cli-grant-no-longer-holds-anything-on-project = { $value0 } ya no tiene ningún permiso en { $value1 }.
cli-grant-held-nothing-on-project-nothing-changed = { $value0 } no tenía ningún permiso en { $value1 }; no se cambió nada.
cli-grant-every-project-of-workspace = todos los proyectos de { $value0 }
cli-install-instructions-would-write-into = # Se escribiría en: { $value0 }{ "\u000A" }
cli-install-instructions-getting-cwd-for-install-instructions-target = obteniendo el CWD para el destino de install-instructions
cli-install-instructions-note-neither-claude-md-nor-agents-md-exists-in-creating-claude-md-if-you-use = nota: no existe ni CLAUDE.md ni AGENTS.md en { $value0 }; se crea CLAUDE.md. Si usás Codex / OpenCode / Cursor / Gemini CLI / Antigravity CLI / Kimi Code / Kiro CLI, volvé a ejecutar con `--target AGENTS.md`.
cli-install-mcp-ai-memory-this-install-s-hooks-sign-in-with-oidc-keeping-the-auth-token-key = [ai-memory] los hooks de esta instalación inician sesión con OIDC; se mantiene la clave --auth-token en la entrada MCP, como antes, para que lo sigan haciendo
cli-install-mcp-ai-memory-stored-the-bridge-s-key-in-the-mcp-entry-carries-no-token = [ai-memory] se guardó la clave del puente en { $value0 }; la entrada MCP no lleva ningún token
cli-install-mcp-ai-memory-warning-already-holds-a-different-key-for-this-install-s-hooks-kee = [ai-memory] advertencia: { $value0 } ya tiene otra clave para los hooks de esta instalación; se mantiene la clave --auth-token en la entrada MCP, como antes
cli-install-mcp-ai-memory-warning-could-not-store-the-key-under-e-keeping-it-in-the-mcp-entr = [ai-memory] advertencia: no se pudo guardar la clave en { $value0 } ({ $value1 }); se mantiene en la entrada MCP, como antes
cli-install-mcp-prime-agent-reads-the-token-from-prime-agent-token-env-export-it-where-you-l = { "  " }Prime Agent lee el token de ${ $value0 }; exportá esa variable donde iniciás prime-agent.
cli-install-mcp-codex-reads-the-token-from-prime-agent-token-env-export-it-where-you-launch = { "  " }Codex lee el token de ${ $value0 }; exportá esa variable donde iniciás codex.
cli-install-mcp-entry-kept-disabled = { "  " }aviso de ai-memory: { $path } mantiene apagado el servidor MCP '{ $name }', así que { $client } no va a cargar ai-memory hasta que lo vuelvas a activar ahí.
cli-install-mcp-refusing-to-replace-user-owned-opencode-mcp-entry-in-the-selected-major-vers = no se va a reemplazar la entrada MCP de OpenCode '{ $value0 }', que pertenece al usuario, en la ubicación de la versión mayor seleccionada
cli-install-mcp-refusing-to-replace-a-user-owned-opencode-mcp-entry-in-the-selected-major-ve = no se va a reemplazar la entrada MCP de OpenCode '{ $value0 }', que pertenece al usuario, en la ubicación de la versión mayor seleccionada mientras se migra la entrada alternativa generada
cli-install-mcp-ai-memory-warning-preserving-ambiguous-opencode-mcp-entry-in-the-alternate-m = [ai-memory] advertencia: se conserva la entrada MCP ambigua de OpenCode '{ $value0 }' en la ubicación de la versión mayor alternativa
cli-install-mcp-mcp-is-present-but-not-an-object = `mcp` está presente, pero no es un objeto
cli-install-mcp-a-user-owned-opencode-mcp-entry-occupies-the-selected-major-version-location = una entrada MCP de OpenCode que pertenece al usuario ocupa la ubicación de la versión mayor seleccionada, mientras queda una entrada generada en la ubicación alternativa; se conservaron las dos. Pasá --server-url y --auth-token explícitamente después de resolver el conflicto
cli-install-mcp-conflicting-generated-opencode-mcp-entries-exist-in-the-v1-and-v2-locations = hay entradas MCP de OpenCode generadas en conflicto en las ubicaciones V1 y V2; pasá --server-url y --auth-token explícitamente antes de instalar
cli-install-mcp-ai-memory-warning-preserving-user-owned-opencode-mcp-entry-in-the-selected-m = [ai-memory] advertencia: se conserva la entrada MCP de OpenCode que pertenece al usuario en la ubicación de la versión mayor seleccionada; pasá --server-url y --auth-token explícitamente en lugar de deducirlos de ella
cli-install-mcp-internal-unsupported-json-mcp-client = interno: cliente MCP JSON no admitido
cli-install-mcp-mcpservers-is-present-but-not-an-object = `mcpServers` está presente, pero no es un objeto
cli-install-mcp-mcp-servers-is-present-but-not-an-object = `mcp.servers` está presente, pero no es un objeto
cli-install-mcp-servers-is-present-but-not-an-object = `servers` está presente, pero no es un objeto
cli-install-mcp-context-servers-is-present-but-not-an-object = `context_servers` está presente, pero no es un objeto
cli-install-skills-ai-memory-note-skipped-the-grok-first-turn-rule-is-not-grok-home-hooks-ai-me = [ai-memory] nota: se omitió la regla de primer turno de Grok: { $value0 } no es <grok home>/hooks/ai-memory.json, así que no indica ningún directorio de Grok
cli-install-skills-ai-memory-warning-skipped-grok-first-turn-handoff-rule-err = [ai-memory] advertencia: se omitió la regla de traspaso de primer turno de Grok: { $value0 }
cli-list-projects-table-header = { $value0 }  { $value1 }  { $value2 }  { $value3 }  ÚLTIMA ACTUALIZACIÓN{ "\u000A" }
cli-llm-test-provider-is-required-unless-server-is-passed = --provider es obligatorio salvo que se pase --server
cli-llm-test-model-is-required-unless-server-is-passed = --model es obligatorio salvo que se pase --server
cli-llm-test-parsing-ai-memory-llm-headers-llm-headers = analizando AI_MEMORY_LLM_HEADERS / llm_headers
cli-llm-test-building-llm-provider = creando el proveedor de LLM
cli-llm-test-prompt-is-required-unless-server-is-passed = --prompt es obligatorio salvo que se pase --server
cli-llm-test-calling-provider-for-structured-output = llamando al proveedor para obtener una salida estructurada
cli-llm-test-calling-provider = llamando al proveedor
cli-message-popped-message-for-workspace-project = Se tomó el mensaje { $value0 } para { $value1 }/{ $value2 }.
cli-message-pop-stdout-closed = Se tomó el mensaje { $value0 } de la bandeja de entrada de { $value1 }/{ $value2 }, pero stdout se cerró antes de escribirlo y tampoco se pudo escribir en stderr.
cli-message-pop-stdout-closed-copied-to-stderr = Se tomó el mensaje { $value0 } de la bandeja de entrada de { $value1 }/{ $value2 }, pero stdout se cerró antes de escribirlo. La salida de arriba, en stderr, es la única copia.
cli-message-pop-stdout-failed = Se tomó el mensaje { $value0 } de la bandeja de entrada de { $value1 }/{ $value2 }, pero falló la escritura en stdout y tampoco se pudo escribir en stderr.
cli-message-pop-stdout-failed-copied-to-stderr = Se tomó el mensaje { $value0 } de la bandeja de entrada de { $value1 }/{ $value2 }, pero falló la escritura en stdout. La salida de arriba, en stderr, es la única copia.
cli-message-from-agent = { "  " }de: { $value0 }/{ $value1 } (agente: { $value2 })
cli-message-sent-by = { "  " }enviado por: { $value0 }
cli-message-subject = { "  " }asunto: { $value0 }
cli-message-nature = { "  " }naturaleza: { $value0 }
cli-message-intent = { "  " }intención: { $value0 }
cli-message-created = { "  " }creado: { $value0 }
cli-message-evidence = evidencia: { $value0 }
cli-mod-getting-cwd-for-project-auto-detect = obteniendo el CWD para la detección automática del proyecto
cli-move-session-verb-session-from-to = { $value0 } sesión { $value1 } de { $value2 } a { $value3 }:
cli-move-session-session-row = { "  " }fila de sesión:            { $value0 }
cli-move-session-warning-warning = Advertencia: { $value0 }
cli-move-session-would-create-project-absent-created-on-confirm = { "  " }se crearía el proyecto { $value0 } (no existe; se crea con --confirm)
cli-move-session-pre-move-checkpoint-oid = Checkpoint previo al traslado: { $value0 }
cli-move-session-checkpoint-oid = Checkpoint: { $value0 }
cli-move-session-verb-moved-of-total-session-s-from-to = { $value0 } { $value1 } de { $value2 } sesión(es) de { $value3 } a { $value4 }:
cli-move-session-table-header = { $value0 } { $value1 } { $value2 } { $value3 } { $value4 } { $value5 } cwd
cli-move-session-note-rehomed-session-s-marked-re-home-already-had-their-session-row-in-the-d = Nota: { $value0 } sesión(es) marcada(s) para reubicar ya tenían su fila de sesión en el destino; solo se reunieron sus filas sueltas (los conteos de arriba).
cli-move-session-warning-warned-session-s-have-a-cwd-whose-basename-is-not-the-destination-pr = Advertencia: { $value0 } sesión(es) tienen un cwd cuyo nombre de carpeta no es el proyecto de destino; las sesiones nuevas desde esos directorios se siguen resolviendo por el nombre de carpeta, salvo que un marcador .ai-memory.toml fije el proyecto.
cli-move-session-gathering-observations-out-of-scopes-into-destination = { "  " }reuniendo observaciones de { $value0 } alcances en { $value1 }:
cli-move-session-observation-s = { "    " }{ $value0 }/{ $value1 }: { $value2 } observación(es)
cli-move-session-note-this-empties-every-scope-listed-above-not-only-the-one-named-as-the-sou = { "  " }Nota: esto vacía todos los alcances listados arriba, no solo el indicado como origen. Si más adelante devolvés la sesión, todas las filas vuelven a un único proyecto — la división que se muestra acá no se restaura.
cli-move-session-observations = { "  " }observaciones:             { $value0 }
cli-move-session-handoffs = { "  " }traspasos:                 { $value0 }
cli-move-session-consolidation-jobs = { "  " }tareas de consolidación:   { $value0 }
cli-move-session-auto-improve-runs = { "  " }ejecuciones de automejora: { $value0 }
cli-move-session-auto-improve-claims = { "  " }reservas de automejora:    { $value0 }
cli-move-session-page-page-version-s-moved-retired = { "  " }página:                    { $value0 } ({ $value1 } versión(es) movida(s), { $value2 } retirada(s))
cli-profile-profile-on-share-deployment-server = Perfil: activado ({ $value0 }; servidor { $value1 })
cli-profile-profile-off-deployment-server = Perfil: desactivado (servidor { $value0 })
cli-profile-enabled-share = { "  " }enabled = { $value0 }, share = { $value1 }
cli-profile-scope-entr-digest-of-bytes = { "  " }alcance: { $value0 }/{ $value1 } — { $value2 } { $value3 ->
        [one] entrada
       *[other] entradas
    }, resumen { $value4 } de { $value5 } bytes
cli-profile-scope-one-private-profile-per-user-pass-user-name-to-inspect-one = { "  " }alcance: un perfil privado por usuario; pasá --user <nombre> para ver uno
cli-profile-scope-no-profile-entries-yet = { "  " }alcance: todavía no hay entradas en el perfil
cli-profile-digest-at-session-start-baseline-for-new-projects-bytes = { "  " }resumen al iniciar la sesión: { $value0 } (base para proyectos nuevos: { $value1 } bytes)
cli-profile-min-projects-apply-max-lines-llm = { "  " }min_projects = { $value0 }, apply_max_lines = { $value1 }, llm = { $value2 }
cli-profile-every-project-contributes = { "  " }todos los proyectos contribuyen
cli-profile-projects-that-opted-out-profile-contribute-false = { "  " }proyectos que optaron por no contribuir ([profile] contribute = false):
cli-profile-listing-the-profile = listando el perfil
cli-profile-no-profile-entries-yet = Todavía no hay entradas en el perfil.
cli-profile-forgot-the-git-history-keeps-it = Se olvidó { $value0 } (el historial de git lo conserva).
cli-profile-was-not-in-the-profile-nothing-changed = { $value0 } no estaba en el perfil; no se cambió nada.
cli-profile-reviewing-the-profile = revisando el perfil
cli-profile-the-profile-is-off-on-this-server = El perfil está desactivado en este servidor.
cli-profile-profile-share-entr = Perfil ({ $value0 }): { $value1 } { $value2 ->
        [one] entrada
       *[other] entradas
    }
cli-profile-next-pass-will-update = La próxima pasada va a actualizar: { $value0 }
cli-profile-not-in-the-profile-yet-needs-more-projects-or-say-it-as-a-general-rule = Todavía fuera del perfil (necesita más proyectos, o decilo como regla general):
cli-profile-project-more-needed-people = { "  " }{ $value0 } ({ $value1 } { $value2 ->
        [one] proyecto
       *[other] proyectos
    }, faltan { $value3 } más{ $value4 })
cli-profile-edited-by-hand-left-alone = Editada a mano, se dejó como está: { $value0 }
cli-profile-forgotten-stays-out-until-you-say-it-again = Olvidada, queda afuera hasta que lo vuelvas a decir: { $value0 }
cli-profile-fix-a-wrong-entry-ai-memory-profile-forget-path-reword-it-by-editing-the-pag = Para corregir una entrada equivocada: `ai-memory profile forget <path>`; para reformularla, editá la página (a partir de ahí queda a tu cargo).
cli-profile-rebuilding-the-profile = reconstruyendo el perfil
cli-profile-rebuilt-the-profile-read-project-new-candidate-entr-written-unchanged = Se reconstruyó el perfil { $value0 }: { $value1 } { $value2 ->
        [one] proyecto leído
       *[other] proyectos leídos
    }, { $value3 } { $value4 ->
        [one] candidato nuevo
       *[other] candidatos nuevos
    }, { $value5 } { $value6 ->
        [one] entrada escrita
       *[other] entradas escritas
    }, { $value7 } sin cambios.
cli-profile-llm-calls-fell-back-to-the-zero-llm-path = { "  " }Llamadas al LLM: { $value0 } ({ $value1 } recurrieron a la ruta sin LLM)
cli-profile-left-alone-edited-by-hand = { "  " }se dejaron como están (editadas a mano): { $value0 }
cli-profile-error-error = { "  " }error: { $value0 }
cli-profile-reading-the-current-directory = leyendo el directorio actual
cli-profile-reading-the-profile-entries-for-this-project = leyendo las entradas del perfil para este proyecto
cli-profile-does-not-exist-nothing-to-remove = { $value0 } no existe; no hay nada que quitar.
cli-profile-has-no-profile-block-nothing-to-remove = { $value0 } no tiene bloque de perfil; no hay nada que quitar.
cli-profile-removed-it-held-only-the-profile-block = { $value0 }: eliminado (solo contenía el bloque de perfil)
cli-profile-profile-block-removed = { $value0 }: bloque de perfil quitado ({ $value1 })
cli-project-setting-project-access = configurando el acceso al proyecto
cli-project-repo-is-now-was = { $value0 } ahora es { $value1 } (antes era { $value2 }).
cli-project-repo-was-already-nothing-changed = { $value0 } ya era { $value1 }; no se cambió nada.
cli-project-these-users-have-written-to-repo-and-hold-no-grant-so-they-are-now-refused = Estos usuarios escribieron en { $value0 } y no tienen ningún permiso otorgado, así que ahora se les niega el acceso:
cli-project-grant-the-ones-who-should-keep-access-ai-memory-user-grant-user-name-workspa = Otorgales permiso a quienes deban conservar el acceso: ai-memory user grant --user <nombre> --workspace { $value0 } --project { $value1 } --level write
cli-project-registry-canonicalizing-project-binding-checkout = normalizando el checkout del vínculo del proyecto
cli-project-registry-locking-client-project-registry = bloqueando el registro de proyectos del cliente
cli-project-registry-serializing-client-project-registry = serializando el registro de proyectos del cliente
cli-read-page-path = ruta: { $value0 }{ "\u000A" }
cli-read-page-source = origen: { $value0 }{ "\u000A" }
cli-recent-page-s = { $value0 } página(s):{ "\u000A" }
cli-recovery-acquiring-the-recovery-spool-lock = obteniendo el bloqueo del spool de recuperación
cli-recovery-restoring-previously-quarantined-hook-events = restaurando eventos de hooks que estaban en cuarentena
cli-recovery-quarantining-correlated-hook-events = poniendo en cuarentena los eventos de hooks correlacionados
cli-recovery-restoring-quarantined-hook-events = restaurando los eventos de hooks en cuarentena
cli-recovery-ai-memory-server-at-is-unreachable-nothing-to-recover-yet = ai-memory: no se puede acceder al servidor en { $value0 } — todavía no hay nada para recuperar.
cli-recovery-journal-unreadable-error = { "  " }diario: no se puede leer ({ $value0 })
cli-recovery-journal-entr-await-recovery-degraded-launch-es-failed-transcript-import-s = { "  " }diario: { $value0 } { $value1 ->
        [one] entrada
       *[other] entradas
    }{ $value2 ->
        [one] { " espera" }
       *[other] { " esperan" }
    } la recuperación ({ $value3 } inicio(s) degradado(s), { $value4 } importación(es) de transcripción fallida(s))
cli-recovery-spool-hook-event-s-queued-locally = { "  " }spool:   { $value0 } evento(s) de hooks en cola local
cli-recovery-start-the-server-or-fix-ai-memory-server-url-then-run-ai-memory-recover-agai = Iniciá el servidor (o corregí AI_MEMORY_SERVER_URL) y después volvé a ejecutar `ai-memory recover`.
cli-recovery-ai-memory-recovering-against = ai-memory: recuperando contra { $value0 }…
cli-recovery-spool-another-drainer-held-the-lock-transcript-recovery-was-deferred = { "  " }spool: otro proceso de vaciado tenía el bloqueo; se postergó la recuperación de transcripciones
cli-recovery-spool-hook-event-s-delivered-remain-queued-dropped = { "  " }spool: { $value0 } evento(s) de hooks entregado(s), { $value1 } siguen en cola, { $value2 } descartado(s)
cli-recovery-recovery-is-incomplete-because-hook-events-remain-queued-or-were-dropped-exa = { "  " }la recuperación está incompleta porque quedan eventos de hooks en cola o se descartaron; las transcripciones con correlación exacta todavía pueden reemplazar los eventos en cuarentena
cli-recovery-in = { "  " }[{ $value0 }] { $value1 } { $value2 } en { $value3 }/{ $value4 } — { $value5 }
cli-recovery-events = { " " }({ $value0 } eventos)
cli-recovery-recovered-event-s-across-journal-entr-failed-remain = se recuperaron { $value0 } evento(s) en { $value1 } { $value2 ->
        [one] entrada
       *[other] entradas
    } del diario de recuperación; { $value3 } fallaron; quedan { $value4 }
cli-recovery-recovery-journal-error-error = error en el diario de recuperación: { $value0 }
cli-recovery-failed-entries-stay-journaled-with-their-reason-fix-the-cause-and-re-run-ai = las entradas fallidas quedan en el diario de recuperación con su motivo; corregí la causa y volvé a ejecutar `ai-memory recover` (repetirlo es seguro — las importaciones se deduplican)
cli-reindex-opening-store-for-reindex = abriendo el almacén para reindexar
cli-reindex-checking-whether-the-sqlite-store-is-clean-for-reindex = comprobando si el almacén SQLite está limpio para reindexar
cli-reindex-opening-wiki = abriendo la wiki
cli-reindex-rebuilding-index-from-wiki = reconstruyendo el índice a partir de wiki/
cli-rename-project-one-of-from-or-project-id-is-required = se requiere --from o --project-id
cli-rename-workstream-getting-managed-workstream-checkout = obteniendo el checkout del workstream gestionado
cli-rename-workstream-workstream-already-has-that-name = El workstream '{ $value0 }' ya tiene ese nombre.{ "\u000A" }
cli-rename-workstream-renamed-workstream-to-id = Se renombró el workstream '{ $value0 }' a '{ $value1 }'.{ "\u000A" }    id: { $value2 }{ "\u000A" }
cli-repair-backfill-timestamps-note-returned-the-maximum-scanned-sessions-for-this-checkout-older-sessions = { "  " }nota: { $value0 } devolvió la cantidad máxima de sesiones revisadas para este checkout; puede haber sesiones más antiguas que no se tuvieron en cuenta.
cli-restore-agents-backup-archive-not-found-at = no se encontró el archivo de copia de seguridad en { $value0 }
cli-restore-agents-creating-restore-staging-directory = creando el directorio de preparación de la restauración
cli-restore-agents-parsing-agent-backup-manifest = analizando el manifiesto de la copia de seguridad de agentes
cli-restore-agents-archive-manifest-schema-version-is-not-supported-supported-1 = la versión de esquema { $value0 } del manifiesto del archivo no es compatible (compatibles: 1..={ $value1 })
cli-restore-agents-archive-manifest-contains-duplicate-asset-path = el manifiesto del archivo contiene la ruta de recurso duplicada { $value0 }
cli-restore-agents-archive-manifest-references-missing-asset = el manifiesto del archivo hace referencia al recurso faltante { $value0 }
cli-restore-agents-archive-asset-is-missing-its-required-sha-256-checksum = al recurso { $value0 } del archivo le falta el checksum SHA-256 obligatorio
cli-restore-agents-sha-256-integrity-mismatch-for-asset-expected-got = Error de integridad SHA-256 en el recurso { $value0 }: se esperaba { $value1 }, se obtuvo { $value2 }
cli-restore-agents-archive-asset-has-unsafe-permission-bits-o = el recurso { $value0 } del archivo tiene bits de permisos inseguros { $value1 }
cli-restore-agents-archive-manifest-maps-more-than-one-asset-to = el manifiesto del archivo asigna más de un recurso a { $value0 }
cli-restore-agents-refusing-to-replace-non-file-destination = no se va a reemplazar el destino { $value0 } porque no es un archivo
cli-restore-agents-archive-contains-unmanifested-asset = el archivo contiene el recurso { $value0 }, que no figura en el manifiesto
cli-restore-agents-all-identical-count-selected-assets-are-already-identical-on-host-nothing-to = Los { $value0 } recursos seleccionados ya son idénticos en el host. No hay nada para restaurar.
cli-restore-agents-no-archive-assets-matched-the-selected-agent-and-scope-filters = Ningún recurso del archivo coincide con los filtros de agente y alcance seleccionados.
cli-restore-agents-restoration-complete-created-updated-identical-skipped-existing = { "\u000A" }Restauración completa: { $value0 } creados, { $value1 } actualizados, { $value2 } idénticos, { $value3 } omitidos (ya existían).
cli-restore-agents-note-this-archive-contains-sanitized-configurations-restored-mcp-configs-may = Nota: este archivo contiene configuraciones sanitizadas. Puede que tengas que reemplazar los valores '[REDACTED:...]' de las configuraciones MCP restauradas por credenciales válidas.
cli-restore-agents-skip-already-exists-pass-force-to-overwrite = { "  " }[OMITIDO] { $value0 } (ya existe; pasá --force para sobrescribirlo)
cli-restore-agents-updated = { "  " }actualizado { $value0 }
cli-restore-agents-created = { "  " }creado { $value0 }
cli-restore-agents-restore-preview-dry-run-pass-apply-to-execute = Vista previa de la restauración (simulación; pasá --apply para ejecutarla):{ "\u000A" }
cli-restore-agents-asset-row = { "  " }{ $value0 } [{ $value1 }] { $value2 } ({ $value3 } bytes) -> { $value4 }
cli-restore-agents-skipped-identical-count-identical-files = { "\u000A" }  (se omitieron { $value0 } archivos idénticos)
cli-restore-agents-note-archive-contains-sanitized-configurations-with-redacted-credentials = { "\u000A" }  Nota: el archivo contiene configuraciones sanitizadas con credenciales ocultadas.
cli-restore-agents-review-the-archive-source-and-listed-destinations-skills-plugins-and-instruc = { "\u000A" }Revisá el origen del archivo y los destinos listados: las skills, los plugins y las instrucciones son contenido activo. Volvé a ejecutar con `--apply` para restaurar.
cli-restore-page-restoring-page-via-server = restaurando la página a través del servidor
cli-resume-reading-the-current-checkout = leyendo el checkout actual
cli-search-no-results-for-query = no hay resultados para { $value0 }{ "\u000A" }
cli-search-result-s-for-query = { $value0 } resultado(s) para { $value1 }:{ "\u000A" }
cli-search-scoped-hit = { "  " }{ $value0 }/{ $value1 }  { $value2 }  rank={ $value3 }
cli-search-hit = { "  " }{ $value0 }  rank={ $value1 }
cli-service-host-locating-the-running-ai-memory-binary = buscando el binario de ai-memory en ejecución
cli-service-host-the-service-host-supervisor-stopped-unexpectedly = el supervisor de service-host se detuvo de forma inesperada
cli-setup-locating-your-home-directory = buscando tu directorio personal
cli-setup-create-the-data-dir-and-write-with-a-new-root-bearer-token-in-auth-tokens-de = { "  " }- crear el directorio de datos { $value0 } y escribir { $value1 } (con un token bearer root nuevo en auth-tokens/default si el directorio de datos es nuevo)
cli-setup-keep-the-existing-install-at = { "  " }- mantener la instalación existente en { $value0 } ({ $value1 })
cli-setup-install-and-start-a-at = { "  " }- instalar e iniciar un { $value0 } en { $value1 }{ $value2 }
cli-setup-service-reason-2 = { "  " }- servicio: { $value0 }
cli-setup-model-download = La próxima vez que arranque, el servidor va a descargar el modelo local de embeddings { $value0 } (unos { $value1 } MB) de { $value2 } a { $value3 }. La solicitud no envía ningún dato tuyo; Hugging Face ve tu dirección IP y la hora. Para desactivarlo, definí `embedding_provider = "none"` en { $value4 } antes de que arranque el servidor.
cli-setup-model-download-no-config = Ese archivo todavía no existe: ejecutá `ai-memory init` para crearlo, editalo y después ejecutá `ai-memory setup`.
cli-setup-wire-no-agent-none-name-one-with-agent-name = { "  " }- no conectar ningún agente: ninguno { $value0 }; indicá uno con --agent <nombre>
cli-setup-wire-these-agents = { "  " }- conectar estos agentes:
cli-setup-number-name-leave-it-to-its-enabled-ai-memory-plugin-which-carries-the-hooks = { "      " }{ $value0 }. { $value1 }: dejarlo en manos de su plugin de ai-memory activado ({ $value2 }), que incluye los hooks, la entrada MCP y las skills
cli-setup-number-name-mcp-skills-why = { "      " }{ $value0 }. { $value1 }: { $value2 } + skills ({ $value3 })
cli-setup-check-healthz-memory-status-and-doctor-read-only = { "  " }- comprobar /healthz, memory_status y doctor (solo lectura)
cli-setup-also-supported-not-in-this-plan-add-with-agent-name = También compatibles, fuera de este plan (agregalos con --agent <nombre>): { $value0 }
cli-setup-nothing-was-changed-there-is-no-terminal-to-confirm-this-plan-on-re-run-ai-m = no se cambió nada: no hay una terminal donde confirmar este plan. Volvé a ejecutar `ai-memory setup --yes` para aplicarlo.
cli-setup-proceed-y-n-or-type-the-numbers-of-the-agents-to-wire-e-g-1-3 = ¿Continuar? [s/N], o escribí los números de los agentes que querés conectar (p. ej., 1 3):{ " " }
cli-setup-proceed-y-n = ¿Continuar? [s/N]{ " " }
cli-setup-reading-the-answer = leyendo la respuesta
cli-setup-calling-memory-status = llamando a memory_status
cli-setup-web-binding-the-setup-page-to-127-0-0-1 = poniendo la página de configuración inicial a escuchar en 127.0.0.1
cli-setup-web-open-the-setup-page-to-choose-your-agents-and-apply-url = Abrí la página de configuración inicial para elegir tus agentes y aplicar:{ "\u000A" }{ "\u000A" }  { $value0 }{ "\u000A" }
cli-setup-web-it-answers-only-on-this-machine-over-ssh-forward-the-port-first-ssh-l-port-1 = Solo responde en esta máquina. Si estás por SSH, primero redirigí el puerto (`ssh -L { $value0 }:127.0.0.1:{ $value1 } <host>`) y abrí la misma dirección. Presioná Ctrl-C acá para detenerla sin cambiar nada.
cli-setup-web-the-setup-page-was-idle-for-15-minutes-stopping-it = La página de configuración inicial estuvo inactiva 15 minutos; se va a detener.
cli-setup-web-serving-the-setup-page = sirviendo la página de configuración inicial
cli-setup-web-the-setup-page-closed-nothing-was-changed = Se cerró la página de configuración inicial; no se cambió nada.
cli-setup-web-setup-finished-with-problems-see-the-output-on-the-page-or-run-ai-memory-set = la configuración inicial terminó con problemas; mirá la salida en la página o ejecutá `ai-memory setup` acá
cli-setup-web-the-setup-page-stopped-while-setup-was-still-running = la página de configuración inicial se detuvo mientras la configuración todavía estaba en curso
cli-show-canonicalizing-the-current-directory = normalizando el directorio actual
cli-show-invalid-project-name-name-use-lowercase-ascii-letters-digits-dot-dash-or-und = nombre de proyecto inválido { $value0 }: usá letras ASCII en minúscula, dígitos, punto, guion o guion bajo, empezando con una letra o un dígito
cli-show-project-directory-already-exists = el directorio del proyecto ya existe: { $value0 }
cli-show-writing-the-staged-project-marker = escribiendo el marcador de proyecto preparado
cli-show-project-directory-appeared-while-it-was-being-prepared = el directorio del proyecto apareció mientras se estaba preparando: { $value0 }
cli-show-created = creado { $value0 }
cli-status-local-spool-server-unreachable-rendered = spool local (servidor inaccesible): { $value0 }
cli-status-local-spool-server-unreachable = spool local (servidor inaccesible):
cli-status-local-spool-rendered = spool local: { $value0 }
cli-status-local-spool = spool local:
cli-status-pending = { "  " }pendientes:  { $value0 }
cli-status-oldest = { "  " }más antiguo: { $value0 }
cli-status-retries = { "  " }reintentos:  { $value0 }
cli-status-the-spool-is-full-events-newly-captured-events-are-dropped-until-space-is-av = { "  " }El spool está lleno ({ $value0 } eventos): los eventos capturados nuevos se descartan hasta que haya espacio. Volvé a levantar el servidor para frenar la pérdida.
cli-status-the-spool-is-full-events-newly-captured-events-are-dropped-until-space-is-av-reachable = { "  " }El spool está lleno ({ $value0 } eventos): los eventos capturados nuevos se descartan hasta que haya espacio.
cli-status-event-s-are-queued-locally-and-will-be-delivered-once-the-server-is-reachabl = { "  " }{ $value0 } evento(s) en cola local; se van a entregar cuando el servidor vuelva a estar accesible.
cli-status-event-s-are-queued-locally = { "  " }{ $value0 } evento(s) en cola local.
cli-status-windows-logon-server-unreachable-rendered = inicio de sesión de Windows (servidor inaccesible): { $value0 }
cli-status-windows-logon-rendered = inicio de sesión de Windows: { $value0 }
cli-status-server-reachable-unauthenticated = el servidor está accesible en { $url }, pero esta solicitud no se autenticó (status revisa AI_MEMORY_AUTH_TOKEN, [auth].bearer_token_file o ai-memory login; no se usa el --auth-token del hook)
cli-status-server-reachable-forbidden = el servidor está accesible en { $url }, pero status requiere permisos de root/administrador en un servidor multiusuario
cli-status-server-reachable-error = el servidor está accesible en { $url }, pero devolvió el estado { $status }
cli-status-server-reachable-unprocessed = el servidor está accesible en { $url }, pero no se pudo procesar la respuesta
cli-uninstall-warning-skipping-the-active-omp-profile-error = advertencia: se omite el perfil activo de OMP: { $value0 }
cli-uninstall-warning-skipping-symlinked-claude-settings = advertencia: se omite la configuración de Claude Code enlazada simbólicamente: { $value0 }
cli-uninstall-getting-cwd-for-hook-removal = obteniendo el CWD para quitar los hooks
cli-uninstall-getting-cwd-for-instruction-removal = obteniendo el CWD para quitar las instrucciones
cli-uninstall-getting-cwd-for-skill-removal = obteniendo el CWD para quitar las skills
cli-uninstall-nothing-to-remove-ai-memory-wiring-not-found = No hay nada que quitar. No se encontró la conexión de ai-memory.
cli-uninstall-would-remove-from = se quitaría { $value0 } de { $value1 }
cli-uninstall-would-delete = se eliminaría { $value0 } ({ $value1 })
cli-uninstall-skipped-because-it-no-longer-looks-like-an-ai-memory-generated = se omitió { $value0 } porque ya no parece un { $value1 } generado por ai-memory
cli-uninstall-deleted = ✓ eliminado { $value0 }
cli-uninstall-removed-empty-directory = ✓ se eliminó el directorio vacío { $value0 }
cli-uninstall-stopped-and-removed-the-user-service = ✓ se detuvo y eliminó el servicio de usuario { $value0 }
cli-uninstall-would-stop-and-remove-the-user-service = se detendría y eliminaría el servicio de usuario { $value0 }
cli-uninstall-leaving-ai-memory-setup-did-not-write-it-or-it-was-edited-since-remove-it-yo = se deja { $value0 }: `ai-memory setup` no lo escribió o se editó después; eliminalo vos si ejecuta ai-memory
cli-uninstall-wiring-removed-ai-memory-s-server-data-live-in-its-container-volume = Conexión eliminada. El servidor y los datos de ai-memory viven en su contenedor/volumen —
cli-uninstall-tear-those-down-manually = eliminalos a mano:
cli-uninstall-docker-compose-f-docker-docker-compose-yml-down-v = { "  " }docker compose -f docker/docker-compose.yml down -v
cli-uninstall-docker-volume-rm-ai-memory-data-if-you-used-the-default-volume = { "  " }docker volume rm ai-memory-data   # si usaste el volumen predeterminado
cli-uninstall-rm-f-bin-ai-memory-the-wrapper-script-if-installed = { "  " }rm -f bin/ai-memory               # el script wrapper, si está instalado
cli-uninstall-local-data-dir-was-left-intact-to-wipe-it-ai-memory-reset-confirm-or-re-run = El directorio de datos local quedó intacto. Para borrarlo: `ai-memory reset --confirm` (o volvé a ejecutar con --purge-data).
cli-upgrade-already-up-to-date-current = ya está actualizado ({ $value0 })
cli-upgrade-no-github-release-asset-for-this-os-arch = no hay un recurso de versión de GitHub para este sistema operativo/arquitectura
cli-upgrade-creating-extract-temp-dir = creando el directorio temporal de extracción
cli-upgrade-extracting-release-archive = extrayendo el archivo de la versión
cli-upgrade-downloading-asset-tag = → descargando { $value0 } ({ $value1 })
cli-upgrade-release-archive-checksum-mismatch-expected-expected-got-actual = el checksum del archivo de la versión no coincide (se esperaba { $value0 }, se obtuvo { $value1 })
cli-upgrade-checksum-ok = { "  " }✓ checksum correcto
cli-upgrade-executable-has-no-parent-directory = el ejecutable no tiene directorio padre
cli-upgrade-replacing = → reemplazando { $value0 }
cli-upgrade-refreshing = → actualizando { $value0 }
cli-upgrade-skipping-unknown-staged-agent-dir-name = { "  " }(se omite el directorio de agente preparado desconocido `{ $value0 }`)
cli-user-creating-human-user = creando el usuario humano
cli-user-listing-users = listando los usuarios
cli-user-no-registered-users = (no hay usuarios registrados)
cli-user-resetting-password = restableciendo la contraseña
cli-user-disabling-user = desactivando el usuario
cli-user-disabled-user = ✓ se desactivó el usuario '{ $value0 }'
cli-user-enabling-user = activando el usuario
cli-user-enabled-user = ✓ se activó el usuario '{ $value0 }'
cli-user-patching-user = modificando el usuario
cli-user-updated-user = ✓ se actualizó el usuario '{ $value0 }' ({ $value1 })
cli-user-verb-user = ✓ usuario '{ $value1 }': { $value0 }
cli-user-name-name = { "  " }nombre: { $value0 }
cli-user-email-email = { "  " }email:  { $value0 }
cli-user-role-store-this-temporary-password-now-it-will-not-be-shown-again-the-user-m = { "  " }rol:    { $value0 }{ "\u000A" }{ "\u000A" }Guardá esta contraseña temporal ahora — NO se va a volver a mostrar. El usuario tiene que cambiarla la próxima vez que inicie sesión.
cli-user-password-not-delivered = El servidor definió una contraseña temporal para el usuario '{ $value0 }', pero stdout se cerró antes de escribirla. Ejecutá `ai-memory user reset-password { $value0 }` para obtener una nueva.
cli-user-password-write-failed = El servidor definió una contraseña temporal para el usuario '{ $value0 }', pero falló la escritura en stdout. Ejecutá `ai-memory user reset-password { $value0 }` para obtener una nueva.
cli-workstreams-inspecting-managed-workstream-checkout = inspeccionando el checkout del workstream gestionado
cli-workstreams-workstream-pagination-offset-overflow = desbordamiento del desplazamiento de paginación de workstreams
cli-workstreams-managed-workstreams-for-workspace-project = Workstreams gestionados para { $value0 }/{ $value1 }:{ "\u000A" }
cli-write-page-reading-body-from-stdin = leyendo el cuerpo desde stdin
cli-write-page-writing-page-via-server = escribiendo la página a través del servidor
cli-install-hooks-internal-the-muse-settings-path-is-resolved-before-apply = interno: la ruta de configuración de Muse se resuelve antes de aplicar
cli-install-hooks-could-not-resolve-current-dir-for-grok-project-configuration = no se pudo resolver el directorio actual para la configuración de proyecto de Grok
cli-install-hooks-grok-project-configuration-may-override-grok-home-pass-explicit-server-url-a = La configuración de proyecto de Grok { $value0 } puede sobrescribir GROK_HOME; pasá --server-url y --auth-token explícitamente en lugar de deducir la configuración MCP
cli-presentation-doctor-capture-coverage = DIAGNÓSTICO / cobertura de captura
cli-presentation-connection = Conexión
cli-presentation-capture-coverage-for-server = Cobertura de captura de { $value0 }/{ $value1 } (servidor { $value2 })
cli-presentation-identity-server = { "  " }identidad: { $value0 } ({ $value1 }, servidor { $value2 })
cli-presentation-identity-unavailable = { "  " }identidad: no disponible
cli-presentation-auth = { "  " }autenticación: { $value0 }
cli-presentation-ai-memory-capture-owner-is-active-native-capture-is-suppressed-in-this-proce = { "  " }AI_MEMORY_CAPTURE_OWNER está activo: la captura nativa está suprimida en este proceso.{ "\u000A" }  Confirmá que el productor externo esté entregando eventos.
cli-presentation-capture-coverage-unavailable = { "  " }cobertura de captura: no disponible ({ $value0 })
cli-presentation-capture-health = Estado de la captura
cli-presentation-recent-window-all-on-disk-sessions = { "  " }período reciente: todas las sesiones en disco{ "\u000A" }
cli-presentation-recent-window-last-days = { "  " }período reciente: últimos { $value0 } días{ "\u000A" }
cli-presentation-the-settings-marker-has-an-invalid-capture-section-it-fails-closed-file-and = ⚠ { $value0 }: el marcador de configuración tiene una sección `[capture]` inválida.{ "\u000A" }  Falla de forma cerrada — ahí el contenido de las herramientas de archivos y de shell se reduce a metadatos, no se filtra nada — pero sus exclusiones `ignore_paths` NO se aplican mientras siga siendo inválida. Corregí el TOML y volvé a ejecutar `ai-memory doctor` para confirmarlo.{ "\u000A" }
cli-presentation-note-a-shell-powershell-hook-install-does-not-enforce-capture-policy-v1-excl = Nota: una instalación de hooks shell/PowerShell no aplica la política de captura v1 — el "excluido" de abajo solo vale para una instalación de hooks nativa o una integración generada. Revisá el comando de hook configurado; una simulación de `ai-memory install-hooks` informa la ruta de instalación seleccionada, no la activa.{ "\u000A" }
cli-presentation-no-local-harness-sessions-found-for-this-project-server-capture-counts-are-u = { "  " }No se encontraron sesiones locales de clientes de agente para este proyecto; los conteos de captura del servidor no están disponibles.
cli-presentation-no-local-harness-sessions-found-for-this-project-and-nothing-captured-yet = { "  " }No se encontraron sesiones locales de clientes de agente para este proyecto y todavía no se capturó nada.
cli-presentation-agent-coverage = Cobertura de agentes
cli-presentation-agent-row = { "  " }{ $value0 } { $value1 } { $value2 } locales ({ $value3 } recientes) → { $value4 } capturadas
cli-presentation-no-captured-session-check-the-external-producer-and-repository-policy = { "      " }Ninguna sesión capturada: revisá el productor externo y la política del repositorio.
cli-presentation-ran-here-but-nothing-was-captured-install-its-hook-ai-memory-install-hooks-a = { "      " }└ se ejecutó acá, pero no se capturó nada — instalá su hook:{ "\u000A" }        ai-memory install-hooks --agent { $value0 } --apply
cli-presentation-claude-code-uncaptured-may-be-an-sdk-or-acp-host-without-user-setting-sources = { "      " }  si lo lanzó un host SDK/ACP (--setting-sources sin `user`, o CLAUDE_AGENT_SDK_*), los hooks y plugins de nivel de usuario no se cargan; instalalo en la carpeta de lanzamiento:{ "\u000A" }        ai-memory install-hooks --agent claude-code --apply --config-file <launch-dir>/.claude/settings.local.json
cli-presentation-count-session-s-contain-events-from-multiple-capture-sources-backfill-can-al = { "      " }{ $value0 } sesión(es) contienen eventos de varias fuentes de captura.{ "\u000A" }      La importación del historial también puede mezclar metadatos de origen; esto no prueba que haya captura duplicada.
cli-presentation-native-memory-file = { "      " }memoria nativa: { $value0 } ({ $value1 } { $value2 ->
        [one] archivo
       *[other] archivos
    })
cli-presentation-capture = { "      " }captura: { $value0 }
cli-presentation-capture-verdict-unavailable-server-capture-counts-could-not-be-resolved = { "\u000A" }Veredicto de captura no disponible: no se pudieron obtener los conteos de captura del servidor.
cli-presentation-every-harness-that-ran-in-this-project-recently-is-captured-on-the-server = { "\u000A" }✓ Todos los clientes de agente que se ejecutaron hace poco en este proyecto se están capturando en el servidor.
cli-presentation-harness-es-ran-here-recently-with-no-captured-sessions-remedy = { "\u000A" }⚠ { $value0 } cliente(s) de agente se ejecutaron acá hace poco sin sesiones capturadas: { $value1 }.{ "\u000A" }  { $value2 }
cli-presentation-status-memory-capture = ESTADO / memoria y captura
cli-presentation-server = { "  " }servidor:          { $value0 }
cli-presentation-data-dir = { "  " }data-dir:          { $value0 }
cli-presentation-db = { "  " }base:              { $value0 }
cli-presentation-bind = { "  " }escucha en:        { $value0 }
cli-presentation-auth-2 = { "  " }autenticación:     { $value0 }
cli-presentation-memory = Memoria
cli-presentation-pages-all-versions = { "  " }páginas:           { $value0 } (todas las versiones: { $value1 })
cli-presentation-sessions = { "  " }sesiones:          { $value0 }
cli-presentation-observations = { "  " }observaciones:     { $value0 }
cli-presentation-search-index = Índice de búsqueda
cli-presentation-fts-pages-observations = { "  " }fts:               páginas { $value0 }/{ $value1 }; observaciones { $value2 }/{ $value3 }
cli-presentation-embeddings-rows-latest-pages-missing = { "  " }embeddings:        { $value0 } filas; faltan { $value1 } páginas vigentes
cli-presentation-unembeddable-empty-body-no-embedder-can-cover-these = { "    " }sin embedding posible: { $value0 } (cuerpo vacío; ningún modelo de embeddings puede cubrirlas)
cli-presentation-dim-rows = { "    " }{ $value0 }/{ $value1 } dim { $value2 }: { $value3 } filas
cli-presentation-embed-failures-unresolved-recovered-since = { "    " }fallas de embedding: { $value0 } sin resolver ({ $value1 } recuperadas desde entonces)
cli-presentation-storage-links = Almacenamiento y vínculos
cli-presentation-storage-on-disk-reclaimable-pct-1 = { "  " }espacio:           { $value0 } en disco, { $value1 } recuperables ({ $value2 }%)
cli-presentation-filesystem-free = { "    " }libre en el sistema de archivos: { $value0 }
cli-presentation-would-return-it-blocks-writes-while-it-runs = { "    " }`{ $value0 }` lo devolvería (bloquea las escrituras mientras se ejecuta)
cli-presentation-links-latest-page-links-unresolved-stale = { "  " }vínculos:          { $value0 } vínculos de páginas vigentes (sin resolver: { $value1 }, desactualizados: { $value2 })
cli-presentation-typed-edges = { "    " }aristas tipadas: { $value0 }
cli-presentation-wiki-format-migrated-pre-migration-backup-still-on-disk-path = { "  " }formato wiki:      { $value0 }; la copia de seguridad previa a la migración sigue en disco: { $value1 } ({ $value2 })
cli-presentation-wiki-format-migrated = { "  " }formato wiki:      { $value0 }
cli-presentation-capture-delivery = Captura y entrega
cli-presentation-write-queue-queued-capacity = { "  " }cola de escritura: { $value0 }/{ $value1 }
cli-presentation-spool = { "  " }spool:
cli-presentation-pending = { "    " }pendientes:       { $value0 }
cli-presentation-oldest = { "    " }más antiguo:      { $value0 }
cli-presentation-retries = { "    " }reintentos:       { $value0 }
cli-presentation-recovery = { "  " }recuperación:
cli-presentation-journal-journal-pending-pending-journal-degraded-degraded-journal-finish-fai = { "    " }diario:           { $value0 } pendientes ({ $value1 } degradadas, { $value2 } con falla al finalizar)
cli-presentation-error-error = { "    " }error:            { $value0 }
cli-presentation-action-run = { "    " }acción:           ejecutá `{ $value0 }`
cli-presentation-ingest-server-this-process = { "  " }ingesta (servidor, este proceso):
cli-presentation-accepted = { "    " }aceptados:        { $value0 }
cli-presentation-dropped-capture-policy = { "    " }descartados:      { $value0 } (política de captura)
cli-presentation-outcomes-stored-replayed-resumed-ignored-end-failed = { "    " }resultados:       { $value0 } guardados, { $value1 } reproducidos, { $value2 } reanudados, { $value3 } finales ignorados, { $value4 } fallidos
cli-presentation-drops-unauthorized-collision-invalid = { "    " }rechazados:       { $value0 } no autorizados, { $value1 } por colisión, { $value2 } inválidos
cli-presentation-shed-saturated-rate-limited = { "    " }sin atender:      { $value0 } por saturación, { $value1 } por límite de tasa
cli-presentation-last-write = { "    " }última escritura: { $value0 }
cli-presentation-capture-mode-allowlist-repositories-without-a-ai-memory-toml-marker-send-not = { "  " }modo de captura: allowlist — los repositorios sin marcador .ai-memory.toml no envían nada
cli-presentation-optional-models = Modelos opcionales
cli-presentation-providers = { "  " }proveedores:
cli-presentation-llm = { "    " }llm:       { $value0 }
cli-presentation-llm-default = { "    " }llm (predeterminado): { $value0 }
cli-presentation-llm-task = { "    " }llm ({ $value0 }): { $value1 } · { $value2 }
cli-presentation-embedding = { "    " }embedding: { $value0 }
cli-presentation-retry-hint = { "    " }reintento: { $value0 }
cli-presentation-fallback-chain = { "    " }cadena de alternativas:
cli-doctor-an-authorized-write-can-promote-this-project-name-in-place = { "    " }una escritura autorizada puede promover este nombre de proyecto en el lugar{ "\u000A" }
cli-list-projects-no-projects-found = No se encontraron proyectos.{ "\u000A" }
cli-read-page-expired-true = vencida: true{ "\u000A" }
cli-recent-no-recent-pages = no hay páginas recientes{ "\u000A" }
cli-recovery-no-session-id = (sin id de sesión)
cli-setup-named-with-agent = indicado con --agent
cli-workstreams-no-managed-workstreams-for-this-checkout = No hay workstreams gestionados para este checkout.{ "\u000A" }
cli-workstreams-no-linked-harnesses = no hay clientes de agente vinculados
cli-presentation-unavailable = no disponible

cli-help-option-help = Mostrar la ayuda
cli-help-option-version = Mostrar la versión
cli-help-commands = Comandos
cli-parse-unknown-argument = Argumento desconocido
cli-parse-unknown-command = Comando desconocido
cli-parse-missing-command = Se requiere un comando
cli-parse-required-argument = Falta un argumento obligatorio
cli-parse-conflicting-arguments = Los argumentos no se pueden combinar
cli-parse-value-count = Cantidad incorrecta de valores
cli-parse-invalid-value = Valor de argumento inválido
cli-parse-help-hint = Ejecutá 'ai-memory --help' para ver más información.
cli-help-options = Opciones
cli-help-arguments = Argumentos
cli-help-template = { "{before-help}{name} {version}\u000A{about-with-newline}\u000AUso: {usage}\u000A\u000A{all-args}{after-help}" }

cli-http-server-response = { $method } { $path }: el servidor devolvió { $status }: { $detail }
cli-http-configured-server-hint = { "\u000A" }AI_MEMORY_SERVER_URL está definido como { $value0 }, pero no respondió nada (conexión rechazada o tiempo agotado). Revisá que el servidor esté en ejecución, que el puerto sea accesible desde este host y, si es remoto, que la configuración del firewall y del token bearer coincida.
cli-http-default-server-hint = { "\u000A" }AI_MEMORY_SERVER_URL NO está definido; la CLI usó { $value0 } de forma predeterminada y no respondió nada (conexión rechazada o tiempo agotado). Si tu servidor está en otra máquina (por ejemplo, un homelab), ejecutá `export AI_MEMORY_SERVER_URL=http://<server>:49374` y (si la autenticación está activada) `export AI_MEMORY_AUTH_TOKEN=<token>` antes de volver a intentar.
cli-http-unreachable = no se pudo acceder a { $value0 }.{ $value1 }
cli-http-request-failed = La solicitud HTTP a { $value0 } falló

cli-status-client-version = ai-memory { $value0 } (cliente)
cli-status-major-version-mismatch = ⚠ El cliente es { $value0 }, pero el servidor es { $value1 }: entre versiones mayores distintas puede que no entiendan las solicitudes del otro. Actualizá el lado más viejo.
cli-status-provider-disabled = desactivado
cli-status-provider-unknown = { $value0 } desconocido (todavía no hubo llamadas)
cli-status-time-unknown = hora desconocida
cli-status-provider-ok = { $value0 } ok (última llamada: { $value1 })
cli-status-provider-error = { $value0 } error ({ $value1 })
cli-status-last-error = último error: { $value0 }
cli-auth-posture-token = token bearer
cli-auth-posture-loopback = ninguna (loopback) — solución: `{ $value0 }`
cli-auth-posture-none = ninguna — definí AI_MEMORY_AUTH_TOKEN en el servidor

cli-table-workspace = ESPACIO DE TRABAJO
cli-table-project = PROYECTO
cli-table-project-id = ID DEL PROYECTO
cli-table-pages = PÁGINAS

## Interactive selections and setup completion.

cli-picker-project = Proyecto
cli-picker-new-project = + Proyecto nuevo
cli-picker-new-project-detail = crear un directorio e instalar su contexto de agente
cli-picker-agent-title = Agente | { $value0 }
cli-picker-resume-title = Retomar workstream
cli-picker-horizontal-hint = izquierda/derecha: cliente de agente
cli-picker-empty = no hay nada para elegir
cli-picker-no-match = No hay workstreams que coincidan — modificá la búsqueda o presioná Esc para borrarla
cli-picker-search-title = { $title } [{ $matching }/{ $total }] | búsqueda: { $query }
cli-picker-project-name = Nombre del proyecto nuevo
cli-picker-name-required = escribí un nombre
cli-picker-name-policy = usá letras minúsculas, dígitos, punto, guion o guion bajo
cli-picker-name-exists = { $value0 } ya existe acá
cli-picker-create-hint = { "  enter crear | esc cancelar" }
cli-picker-search-hint = { "  escribí para buscar | ↑↓ mover | ←→ cliente | enter elegir | esc borrar/cancelar" }
cli-picker-paged-hint = { "  " }arriba/abajo mover{ $horizontal } | pgup/pgdn página | enter elegir | esc cancelar [{ $selected }/{ $total }]
cli-picker-basic-hint = { "  " }arriba/abajo mover{ $value0 } | enter elegir | esc cancelar
cli-setup-ready-no-agent = ai-memory está configurado, pero no hay ningún agente conectado; ejecutá `ai-memory setup --agent <name>`.
cli-setup-ready-one = ai-memory está configurado. Reiniciá { $value0 } para que cargue los hooks nuevos y la entrada MCP, y después preguntale: "¿Qué recordás de este proyecto?" Responde con las herramientas de ai-memory; una instalación nueva todavía no recuerda nada, y a partir de ahora se captura cada sesión.
cli-setup-ready-many = ai-memory está configurado. Reiniciá { $value0 } para que carguen los hooks nuevos y la entrada MCP, y después preguntale a uno de ellos: "¿Qué recordás de este proyecto?" Responde con las herramientas de ai-memory; una instalación nueva todavía no recuerda nada, y a partir de ahora se captura cada sesión.
cli-setup-codex-trust = ai-memory está instalado, pero Codex todavía no aprobó sus { $count } hook(s) de ai-memory: { $hooks }. Codex omite un hook hasta que lo marcás como confiable, así que hasta entonces las sesiones de Codex no se capturan. Acción necesaria: abrí Codex, ejecutá /hooks y marcalos como confiables. { $closing }
cli-setup-web-sign-in = interfaz web: { $value0 } (el servicio se ejecuta con --enable-web); cuando el navegador te pida nombre de usuario y contraseña, usá cualquier nombre de usuario y el contenido de { $value1 } como contraseña
cli-api-key-confirm-rotate = ¿Rotar la clave de API '{ $value0 }'? Los clientes que usan el secreto anterior van a recibir 401 de inmediato. (s/N) { " " }
cli-api-key-confirm-revoke = ¿Revocar la clave de API '{ $value0 }'? (s/N) { " " }
cli-user-confirm-password = ¿Restablecer la contraseña del usuario '{ $value0 }'? Su contraseña actual deja de funcionar de inmediato. (s/N) { " " }
cli-user-confirm-disable = ¿Desactivar el inicio de sesión humano del usuario '{ $value0 }'? (s/N) { " " }
cli-setup-ready-prefix = { "ai-memory está configurado. " }
cli-config-load-failed = No se pudo cargar la configuración de ai-memory
cli-error-report = Error: { $message }
cli-error-caused-by = Causado por:
cli-run-project-split-explain = 🔀 Esta sesión está en { $workspace }/{ $old } (con el nombre de la carpeta, de antes de que el repositorio tuviera un remote); este checkout ahora es { $workspace }/{ $new }, todavía vacío. Renombrar { $old } → { $new } conserva todas las sesiones y páginas, y el proyecto vacío se guarda como { $archive }.
cli-run-project-split-prompt = ¿Renombrar y continuar? [S/n]{ " " }
cli-run-project-split-repaired = Se renombró { $workspace }/{ $old } → { $workspace }/{ $new }; iniciando la sesión de nuevo.
cli-repair-split-done = Unificado: { $workspace }/{ $project } ahora es el propietario de { $identity }; el proyecto vacío se guarda como { $workspace }/{ $archived }.
cli-reclaim-ledger-versions-breakdown = { $value0 } versión(es) reemplazada(s); { $value1 } versión(es) vigente(s).
cli-reclaim-ledger-versions-would-delete-total = Se eliminarían { $value0 } fila(s) del registro de eventos en { $value1 } ruta(s) del registro de eventos, con { $value2 } de cuerpo de páginas.
cli-reclaim-ledger-versions-deleted-total = Se eliminaron { $value0 } fila(s) del registro de eventos en { $value1 } ruta(s) del registro de eventos, con { $value2 } de cuerpo de páginas.
cli-check-diff-not-a-git-repository = `{ $value0 }` no está dentro de un repositorio git
cli-check-diff-invalid-git-revision = revisión de git no válida `{ $value0 }`: { $value1 }
cli-check-diff-source-files-route-missing = `/api/v1/source-files` devolvió 404; iniciá el servidor con `--enable-api` o `--enable-web` (o actualizá un servidor más antiguo)
cli-check-diff-no-changed-files = No hay archivos modificados en el diff del repositorio.
cli-check-diff-no-matches = Ninguna página de la memoria hace referencia a los { $value0 } archivo(s) modificado(s).
cli-check-diff-matches-header = { $value0 } página(s) de la memoria coinciden con { $value1 } archivo(s) modificado(s):
cli-check-diff-matched-files = archivos: { $value0 }
cli-delete-page-dry-run-would-delete = delete-page --dry-run: se eliminaría { $value0 } en { $value1 }/{ $value2 }
cli-restore-kept-explicit-config = Se conservó la configuración explícita en { $value0 }. La copia del backup está en { $value1 }. Revisala antes de adoptarla, porque una configuración puede ejecutar comandos y redirigir datos.
cli-restore-explicit-config-pepper-mismatch = La restauración se detuvo antes de reemplazar los datos porque las claves de API del backup requieren otro pepper. Configurá el [auth].token_pepper original en la configuración explícita de { $value0 } o mediante AI_MEMORY_AUTH__TOKEN_PEPPER antes de reintentar.
cli-doctor-hook-events-have-no-bounded-timeout-in-value1-run-value2-to-add-one = ⚠ Eventos de hooks de Claude Code sin un tiempo límite acotado: { $value0 } en { $value1 }. Un host saturado puede retener una llamada a una herramienta durante el valor por defecto del harness. Ejecutá `{ $value2 }` para agregar uno.{ "\u000A" }
cli-profile-min-sessions-do-not-record = { "  " }min_sessions = { $value0 }, do_not_record = { $value1 }
cli-profile-blocked-by-do-not-record = Bloqueado de forma permanente por do_not_record: { $value0 }
cli-http-launch-endpoint-hint = El endpoint configurado { $value0 } no devolvió la respuesta de estado esperada de ai-memory. Puede que otro servicio esté usando esta dirección, o que la URL del servidor o el enrutamiento del proxy sean incorrectos. Fijate qué proceso ocupa el puerto y verificá la URL del servidor configurada (incluida su ruta base). Usá un puerto libre para ai-memory y actualizá sus clientes de forma consistente, o mové el servicio en conflicto; después ejecutá `ai-memory setup` en una instalación local. El error HTTP de abajo es la falla original del lanzamiento.
cli-http-launch-route-hint = El endpoint { $value0 } devolvió el JSON de estado esperado, pero rechazó la solicitud del workstream administrado. Verificá que el servidor admita workstreams administrados y que el proxy reenvíe esta ruta y este método HTTP. El error HTTP de abajo es la falla original del lanzamiento.
cli-http-server-response-empty = { $method } { $path }: el servidor devolvió { $status }
cli-http-unexpected-json = se esperaba una respuesta JSON que coincida con este comando; el servidor devolvió una respuesta incompatible
cli-http-launch-response-hint = El endpoint { $value0 } devolvió el JSON de estado esperado, pero la CLI no pudo leer la respuesta del workstream administrado. Es posible que la operación se haya completado. Revisá la respuesta del servidor o del proxy antes de reintentar. A continuación van los detalles de la respuesta original.
cli-redact-nothing = Nada para ocultar: las reglas actuales del sanitizador no coinciden con ningún texto guardado en este alcance.
cli-redact-preview-heading = Las reglas actuales del sanitizador ocultarían:
cli-redact-applied-heading = Ocultado con las reglas actuales del sanitizador:
cli-redact-table-line = { "  " }{ $table }: { $rows } fila(s), { $redactions } ocultamiento(s), { $scanned } fila(s) revisada(s)
cli-redact-kinds = Tipos: { $kinds }
cli-redact-locations-heading = Dónde:
cli-redact-location = { "  " }{ $table } { $workspace }/{ $project }: { $record } ({ $redactions })
cli-redact-locations-truncated = { "  " }Se encontraron más ubicaciones de las que muestra esta lista; las cantidades de arriba las incluyen.
cli-redact-pages-rewritten = Se reescribieron { $count } página(s) vigente(s) a través de la wiki.
cli-redact-page-failure = { "  " }Sin reescribir: { $workspace }/{ $project } { $path } ({ $reason }). Ejecutá el comando de nuevo.
cli-redact-to-apply = No se cambió nada. Para aplicar:
cli-redact-not-covered-heading = Fuera del alcance de este comando:
cli-redact-not-covered-item = { "  " }- { $item }
cli-redact-rotate = Ocultar no vuelve segura una credencial filtrada: rotala.
cli-redact-files-heading = Archivos de la wiki sin fila en el índice:
cli-redact-file-unreadable = { "  " }No se pudo leer: { $workspace }/{ $project } ({ $kind })
cli-redact-file = { "  " }{ $kind } { $workspace }/{ $project }: { $path } ({ $lines } línea(s))
cli-redact-remaining = Siguen coincidiendo después de la ejecución: { $rows } fila(s), { $pages } página(s) vigente(s), { $files } archivo(s).
cli-redact-names-heading = Rutas, nombres y claves que contienen una coincidencia (nunca se reescriben):
cli-redact-name-item = { "  " }{ $table }.{ $column }: { $rows } fila(s)
cli-redact-uncovered-heading = Copias que este comando encontró pero no reescribe:
cli-redact-uncovered-item = { "  " }{ $store }: { $path }
cli-redact-uncovered-truncated = { "  " }Se encontraron más copias de las que muestra esta lista.
cli-redact-compacted = Base compactada: { $bytes } byte(s) devueltos al sistema de archivos.
cli-redact-list-truncated = { "  " }La lista de arriba se cortó; las cantidades incluyen todas las entradas.
cli-redact-complete = Completo: nada que este servidor pueda ver coincide todavía con sus reglas (o con el valor). Una copia guardada transformada (base64, comprimida, partida) no se reconoce.
cli-redact-incomplete-heading = Puede quedar una copia (código de salida 3):
cli-redact-reason-matches-found = { "  " }- se encontraron coincidencias; corré de nuevo con --confirm para redactarlas
cli-redact-reason-matches-remain = { "  " }- quedan coincidencias después de la ejecución; corré el comando de nuevo
cli-redact-reason-files-unreadable = { "  " }- no se pudieron leer los registros de eventos o los archivos de propuestas de un proyecto; revisá su directorio de la wiki y corré de nuevo
cli-redact-reason-names-match = { "  " }- una ruta, un nombre o una clave contiene una coincidencia; renombrá o borrá lo que nombra
cli-redact-reason-git-history = { "  " }- el historial git de la wiki conserva el texto viejo (ver docs/lifecycle-ops.md para reescribirlo)
cli-redact-reason-git-history-unscanned = { "  " }- no se pudo recorrer todo el historial git de la wiki
cli-redact-reason-raw-segments = { "  " }- segmentos de transcripción de ejecuciones gestionadas en raw/ contienen una coincidencia
cli-redact-reason-free-pages = { "  " }- los bytes viejos quedan en el archivo de la base hasta una compactación (--compact)
cli-redact-reason-wal-busy = { "  " }- un lector impidió que terminara la compactación, así que los bytes viejos siguen en el archivo de la base; volvé a ejecutarlo con --compact
cli-redact-value-terminal = --value-stdin lee el valor de la entrada estándar y rechaza una terminal, para que el valor nunca se muestre. Pasalo por un pipe, por ejemplo desde tu gestor de contraseñas.
cli-redact-value-unreadable = --value-stdin no pudo leer el valor de la entrada estándar.
