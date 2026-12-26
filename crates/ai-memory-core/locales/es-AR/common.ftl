## Shared elapsed times and inflected display nouns.

common-time-now = hace un momento
common-time-minutes = { $count ->
    [one] hace { $count } minuto
   *[other] hace { $count } minutos
    }
common-time-hours = { $count ->
    [one] hace { $count } hora
   *[other] hace { $count } horas
    }
common-time-days = { $count ->
    [one] hace { $count } día
   *[other] hace { $count } días
    }
common-time-months = { $count ->
    [one] hace { $count } mes
   *[other] hace { $count } meses
    }
common-time-years = { $count ->
    [one] hace { $count } año
   *[other] hace { $count } años
    }
web-count-session = { $count ->
    [one] sesión
   *[other] sesiones
    }
web-count-event = { $count ->
    [one] evento
   *[other] eventos
    }
web-count-observation = { $count ->
    [one] observación
   *[other] observaciones
    }
web-count-result = { $count ->
    [one] resultado
   *[other] resultados
    }
web-count-message = { $count ->
    [one] mensaje
   *[other] mensajes
    }
web-count-project = { $count ->
    [one] proyecto
   *[other] proyectos
    }
web-count-page = { $count ->
    [one] página
   *[other] páginas
    }
web-count-version = { $count ->
    [one] versión
   *[other] versiones
    }
web-count-guide = { $count ->
    [one] guía
   *[other] guías
    }
web-count-captured-session = { $count ->
    [one] sesión capturada
   *[other] sesiones capturadas
    }
web-count-sanitized-event = { $count ->
    [one] evento sanitizado
   *[other] eventos sanitizados
    }

common-status-active = activo
common-status-interrupted = interrumpido
common-status-completed = completado
common-status-empty = vacío
common-status-pending = pendiente
common-status-claimed = entregado
common-status-cancelled = cancelado
common-status-editing = en edición
common-status-disabled = desactivado
common-status-unknown = desconocido
common-status-ok = ok
common-status-error = error
common-status-warn = advertencia
common-status-open = abierta
common-status-ended = finalizada
common-status-revoked = revocada

## Fixed protocol errors. Wire values remain English.
common-error-invalid-credentials = Usuario o contraseña incorrectos
common-error-auth-unavailable = Autenticación no disponible
common-error-password-confirmation = La confirmación de la contraseña no coincide
common-error-password-reserved = Esta contraseña está reservada y no se puede usar
common-error-password-policy = La contraseña no cumple la política de seguridad (de 12 a 1024 bytes UTF-8)
common-error-csrf = La verificación de seguridad venció. Recargá la página
common-error-password-change = Tenés que cambiar la contraseña
common-error-auth-required = Tenés que iniciar sesión
common-error-login-rate = Demasiados intentos de inicio de sesión. Esperá un momento antes de volver a intentar
common-error-cross-origin = Se rechazó una solicitud de formulario de otro origen
common-error-management-password = Tenés que cambiar la contraseña
common-error-admin = Se requiere acceso de administrador
common-error-password-length = Usá al menos 12 caracteres.
common-error-scope-pair = Indicá el espacio de trabajo y el proyecto
common-error-session-required = El ID de sesión es obligatorio
common-error-files-remain = La eliminación en la base de datos se completó, pero algunos archivos de la wiki no se pudieron quitar. Pedile a un administrador que revise los logs del servidor.
