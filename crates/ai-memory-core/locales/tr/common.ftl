## Paylaşılan geçen süreler ve çekimli görünen adlar.

common-time-now = az önce
common-time-minutes = { $count ->
    [one] { $count } dakika önce
   *[other] { $count } dakika önce
    }
common-time-hours = { $count ->
    [one] { $count } saat önce
   *[other] { $count } saat önce
    }
common-time-days = { $count ->
    [one] { $count } gün önce
   *[other] { $count } gün önce
    }
common-time-months = { $count ->
    [one] { $count } ay önce
   *[other] { $count } ay önce
    }
common-time-years = { $count ->
    [one] { $count } yıl önce
   *[other] { $count } yıl önce
    }
web-count-session = { $count ->
    [one] oturum
   *[other] oturum
    }
web-count-event = { $count ->
    [one] olay
   *[other] olay
    }
web-count-observation = { $count ->
    [one] gözlem
   *[other] gözlem
    }
web-count-result = { $count ->
    [one] sonuç
   *[other] sonuç
    }
web-count-message = { $count ->
    [one] mesaj
   *[other] mesaj
    }
web-count-project = { $count ->
    [one] proje
   *[other] proje
    }
web-count-page = { $count ->
    [one] sayfa
   *[other] sayfa
    }
web-count-version = { $count ->
    [one] sürüm
   *[other] sürüm
    }
web-count-guide = { $count ->
    [one] kılavuz
   *[other] kılavuz
    }
web-count-captured-session = { $count ->
    [one] yakalanan oturum
   *[other] yakalanan oturum
    }
web-count-sanitized-event = { $count ->
    [one] temizlenmiş olay
   *[other] temizlenmiş olay
    }

common-status-active = etkin
common-status-interrupted = kesintiye uğradı
common-status-completed = tamamlandı
common-status-empty = boş
common-status-pending = bekliyor
common-status-claimed = alındı
common-status-cancelled = iptal edildi
common-status-editing = düzenleniyor
common-status-disabled = devre dışı
common-status-unknown = bilinmiyor
common-status-ok = tamam
common-status-error = hata
common-status-warn = uyarı
common-status-open = açık
common-status-ended = sonlandı
common-status-revoked = iptal edildi

## Sabit protokol hataları. İletim değerleri İngilizce kalır.
common-error-invalid-credentials = geçersiz kimlik bilgileri
common-error-auth-unavailable = kimlik doğrulama kullanılamıyor
common-error-password-confirmation = parola onayı eşleşmiyor
common-error-password-reserved = parola ayrılmış
common-error-password-policy = geçersiz parola: ilkeye uymuyor
common-error-csrf = csrf gerekli
common-error-password-change = parola değişikliği gerekli
common-error-auth-required = kimlik doğrulama gerekli
common-error-login-rate = çok fazla giriş denemesi
common-error-cross-origin = Çapraz kaynaklı form isteği reddedildi
common-error-management-password = Parola değişikliği gerekli
common-error-admin = Yönetici erişimi gerekli
common-error-password-length = En az 12 karakter kullanın.
common-error-scope-pair = Hem çalışma alanı hem de proje gerekli
common-error-session-required = Oturum kimliği gerekli
common-error-files-remain = Veritabanı silme işlemi tamamlandı, ancak bazı dosyalar kaldırılamadı. Bir yöneticiden sunucu günlüklerini kontrol etmesini isteyin.
