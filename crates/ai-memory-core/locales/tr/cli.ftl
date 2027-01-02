## İnsanlara yönelik komut çıktıları. Bayrakları, yolları ve tanımlayıcıları olduğu gibi koruyun.

cli-audit-contamination-no-structural-contamination-found-no-session-mis-bucketed-by-cwd-no-project = Yapısal kirlenme bulunamadı (cwd'ye göre yanlış gruplanmış oturum yok, proje adı çakışması yok).
cli-audit-contamination-contamination-audit-session-s-mis-bucketed-project-s-with-a-colliding-name = Kirlenme denetimi: { $value0 } oturum yanlış gruplanmış, { $value1 } projenin adı çakışıyor.
cli-audit-contamination-session-landed-in-but-its-cwd-resolves-to-project = { "  " }[{ $value0 }] { $value1 } oturumu { $value2 }/{ $value3 } içine düştü ancak cwd ({ $value4 }) { $value5 } projesine çözümleniyor
cli-audit-contamination-project-page-s-session-s-last-activity-collides-by-with-add-a-ai-memory-toml = { "  " }[{ $value0 }] { $value1 } projesi ({ $value2 }/{ $value3 }): { $value4 } sayfa, { $value5 } oturum, son etkinlik { $value6 }; { $value7 } nedeniyle { $value8 } ile çakışıyor. Bir `.ai-memory.toml` işaretçisi ekleyin veya `merge-project` çalıştırın.
cli-audit-contamination-in = { "  " }[{ $value0 }] { $value1 } { $value2 }, { $value3 }/{ $value4 } içinde
cli-auth-github-token-client-id-issuer-do-not-apply-to-auth-login-openai-oauth = --github-token / --client-id / --issuer seçenekleri `auth login openai-oauth` için geçerli değildir
cli-auth-issuer-applies-only-to-auth-login-oidc-device = --issuer yalnızca `auth login oidc-device` için geçerlidir
cli-auth-github-token-applies-only-to-auth-login-copilot = --github-token yalnızca `auth login copilot` için geçerlidir
cli-auth-open-this-url-complete = Bu URL'yi açın: { $value0 }
cli-auth-enter-code = Kodu girin: { $value0 }
cli-auth-waiting-for-authorization = Yetkilendirme bekleniyor...
cli-auth-oidc-device-logged-in = oidc-device: oturum açıldı
cli-auth-issuer-issuer = issuer: { $value0 }
cli-auth-token-file = token dosyası: { $value0 }
cli-auth-oidc-device-logged-out = oidc-device: oturum kapatıldı
cli-auth-openai-oauth-token-response-did-not-include-refresh-token = openai-oauth token yanıtı refresh_token içermedi
cli-auth-openai-oauth-logged-in = openai-oauth: oturum açıldı
cli-auth-account-account-id = hesap: { $value0 }
cli-auth-openai-oauth-logged-out = openai-oauth: oturum kapatıldı
cli-auth-copilot-logged-in = copilot: oturum açıldı
cli-auth-copilot-logged-out = copilot: oturum kapatıldı
cli-auth-expires-in = geçerlilik süresi: { $value0 }
cli-auth-openai-oauth-not-logged-in = openai-oauth: oturum açılmadı
cli-auth-copilot-cached-token-valid-no-github-token-stored-for-refresh = copilot: önbelleğe alınmış token geçerli (yenileme için saklanan GitHub token'ı yok)
cli-auth-copilot-not-logged-in-cached-token-expired-and-no-refreshable-github-token-s = copilot: oturum açılmadı (önbelleğe alınmış token'ın süresi doldu ve yenilenebilir GitHub token'ı saklanmamış)
cli-auth-github-token-expires-in = github token geçerlilik süresi: { $value0 }
cli-auth-cached-copilot-token-expires-in = önbelleğe alınmış copilot token geçerlilik süresi: { $value0 }
cli-auth-api-base-api-base-url = api base: { $value0 }
cli-auth-copilot-not-logged-in = copilot: oturum açılmadı
cli-auth-oidc-device-not-logged-in = oidc-device: oturum açılmadı
cli-auto-improve-report-machine-readable = { "\u000A" }--- makine tarafından okunabilir ---
cli-backfill-server-profile-name-was-refused = `{ $value0 }` sunucu profili reddedildi ({ $value1 })
cli-backfill-ai-memory-backfill-of-session-failed-error = ai-memory: { $value0 } oturumu { $value1 } için geriye dönük aktarım başarısız oldu: { $value2 }
cli-backfill-backfill-failed-to-import-of-selected-session-s = geriye dönük aktarım seçilen { $value1 } oturumdan { $value0 } tanesini içe aktaramadı
cli-backup-wrote-backup-to = ✓ yedek { $value0 } konumuna yazıldı ({ $value1 })
cli-bootstrap-note-no-git-found-at-bootstrapping-from-readme-docs-rules-only-git-commit-hi = not: { $value0 } konumunda .git bulunamadı; yalnızca README/docs/kurallardan önyükleme yapılıyor (git-commit geçmişi atlandı). Commit'leri dahil etmek için --repo-path verin veya `git init` çalıştırın.
cli-bootstrap-machine-readable-report = { "\u000A" }--- makine tarafından okunabilir ---{ "\u000A" }{ $value0 }
cli-checkpoints-no-wiki-checkpoints-found = wiki kontrol noktası bulunamadı
cli-check-diff-not-a-git-repository = `{ $value0 }` bir git deposu içinde değil
cli-check-diff-invalid-git-revision = geçersiz git revizyonu `{ $value0 }`: { $value1 }
cli-check-diff-source-files-route-missing = `/api/v1/source-files` 404 döndürdü; sunucuyu `--enable-api` veya `--enable-web` ile başlatın (veya eski bir sunucuyu yükseltin)
cli-check-diff-no-changed-files = Depo farkında (diff) değişen dosya yok.
cli-check-diff-no-matches = Değişen { $value0 } dosyaya atıfta bulunan bellek sayfası yok.
cli-check-diff-matches-header = { $value0 } bellek sayfası değişen { $value1 } dosya ile eşleşiyor:
cli-check-diff-matched-files = dosyalar: { $value0 }
cli-commit-committed = işlendi (committed): { $value0 }
cli-commit-nothing-to-commit = işlenecek (commit edilecek) değişiklik yok{ $value0 }
cli-compact-compact-rewrites-the-whole-database-under-an-exclusive-lock-every-write-bloc = compact tüm veritabanını özel (exclusive) kilit altında yeniden yazar: bitene kadar tüm yazma işlemleri engellenir ve yaklaşık olarak veritabanının kendi boyutu kadar boş disk alanı gerekir.{ "\u000A" }{ "\u000A" }Önce geri kazanılabilir alan için `ai-memory status` çıktısını kontrol edin, ardından:{ "\u000A" }{ "\u000A" }  ai-memory compact --confirm
cli-compact-compacted-reclaimed = Sıkıştırıldı: { $value0 } → { $value1 } ({ $value2 } geri kazanıldı).
cli-compact-nothing-to-reclaim-the-database-had-no-meaningful-free-page-backlog-this-is = Geri kazanılacak alan yok — veritabanında kayda değer bir boş sayfa birikimi yoktu. Yakın zamanda büyük bir silme işlemi yapılmamış bir depo için bu normal bir sonuçtur.
cli-continue-session-no-managed-checkout-is-linked-for-this-server-yet-launch-one-with-ai-memory = bu sunucu için henüz yönetilen bir çalışma kopyası (checkout) bağlanmamış; önce `ai-memory show` veya `ai-memory run <harness>` ile bir tane başlatın
cli-continue-session-skipping-client-registry-has-an-invalid-linked-at-timestamp = { $value0 } atlanıyor: istemci kayıt defterinde geçersiz bir linked_at zaman damgası var
cli-continue-session-skipping-label = { $value0 } atlanıyor: { $value1 }
cli-continue-session-continuing-in = { $value0 }, { $value1 } içinde sürdürülüyor
cli-continue-session-no-linked-checkout-is-still-usable-skipped-pick-one-explicitly-with-ai-memor = bağlı çalışma kopyalarının hiçbiri artık kullanılabilir değil ({ $value0 } atlandı); `ai-memory show` ile açıkça birini seçin
cli-continue-session-checkout-now-resolves-to = çalışma kopyası artık { $value0 }/{ $value1 } olarak çözümleniyor. Yeniden bağlamak için bu çalışma kopyasında `ai-memory run` çalıştırın.
cli-curator-choose-either-dry-run-or-stage-not-both = --dry-run veya --stage seçeneklerinden yalnızca birini seçin, ikisini birden değil
cli-delete-page-path-was-passed-empty-specify-the-wiki-page-path-to-delete = --path boş geçildi; silinecek wiki sayfası yolunu belirtin
cli-delete-page-under = { $value0 } { $value1 }, { $value2 }/{ $value3 } altında
cli-delete-page-dry-run-would-delete = delete-page --dry-run: { $value1 }/{ $value2 } altındaki { $value0 } silinecekti
cli-doctor-resolving-the-current-working-directory = geçerli çalışma dizini çözümleniyor
cli-doctor-invalid-home-route-map-doctor-did-not-query-a-fallback-server-scope = geçersiz ana yol (home route) haritası; doctor yedek sunucu kapsamını sorgulamadı
cli-embed-dry-run-would-embed-would-page-s-skipped-already-up-to-date = dry-run: { $value0 } sayfa gömülecekti (embed), { $value1 } sayfa zaten güncel
cli-export-okf-exported-okf-bundle-to-size-bytes = OKF paketi { $value0 } konumuna dışa aktarıldı ({ $value1 } bayt)
cli-finalize-session-ai-memory-no-home-directory-session-is-finalized-without-its-prompts = ai-memory: ev dizini yok; { $value0 } oturumu istemleri (prompts) olmadan sonlandırıldı
cli-finalize-session-ai-memory-could-not-replay-the-prompts-of-session-error-finalizing-without-t = ai-memory: { $value0 } oturumunun istemleri yeniden oynatılamadı ({ $value1 }); onlar olmadan sonlandırılıyor
cli-handoffs-no-open-handoffs-for-workspace-project = { $value0 }/{ $value1 } için açık devir (handoff) yok.
cli-init-generated-a-root-bearer-token-in-owner-only-the-server-requires-it-on-every = { $value0 } içinde (yalnızca sahibe okunabilir) bir kök bearer token oluşturuldu. Sunucu /healthz dışındaki her yolda bunu gerektirir; kancalar (hooks), CLI ve `ai-memory mcp-bridge` token'ı buradan okur.
cli-init-generating-auth-token-pepper-e = auth token_pepper oluşturuluyor: { $value0 }
cli-llm-test-model = --- model: { $value0 } ---
cli-llm-test-usage-in-out = --- kullanım: in={ $value0 } out={ $value1 } ---
cli-llm-test-server-provider-provider-model-latency-ms = --- sunucu sağlayıcısı: { $value0 } / { $value1 } ({ $value2 } ms) ---
cli-mcp-bridge-stored-bridge-credential-is-blank-repair-or-remove-it-instead-of-falling-bac = saklanan köprü kimlik bilgisi { $value0 } boş; kök (root) kimliğe düşmek yerine onu onarın veya kaldırın
cli-merge-project-exactly-one-of-from-or-from-project-id-is-required = --from veya --from-project-id seçeneklerinden tam olarak biri gereklidir
cli-merge-project-exactly-one-of-into-or-into-project-id-is-required = --into veya --into-project-id seçeneklerinden tam olarak biri gereklidir
cli-merge-project-verb-page-versions-sessions-observations-handoffs-workstreams-page-conflicts = { $value0 } { $value1 } -> { $value2 }: { $value3 } sayfa sürümü, { $value4 } oturum, { $value5 } gözlem, { $value6 } devir, { $value7 } iş akışı (workstream), { $value8 } sayfa çakışması.
cli-merge-project-re-run-the-same-command-with-confirm-to-apply-this-merge = Bu birleştirmeyi uygulamak için aynı komutu --confirm ile yeniden çalıştırın.
cli-merge-project-warning-merge-committed-but-scope-manifest-refresh-failed-warning = uyarı: birleştirme işlendi ancak kapsam bildirim (scope manifest) yenilemesi başarısız oldu: { $value0 }
cli-merge-project-ai-memory-projects-merged-but-the-client-local-checkout-link-could-not-be-up = ai-memory: projeler birleştirildi, ancak istemci-yerel çalışma kopyası bağlantısı güncellenemedi ({ $value0 })
cli-message-reading-message-body-from-stdin-e = ileti gövdesi stdin'den okunuyor: { $value0 }
cli-message-sent-message-from-from-workspace-from-project-to = { $value0 } iletisi { $value1 }/{ $value2 } konumundan { $value3 }/{ $value4 } konumuna gönderildi.
cli-message-no-pending-mailbox-messages-for-workspace-project = { $value1 }/{ $value2 } için bekleyen { $value0 } iletisi yok.
cli-message-pending-mailbox-messages-for-workspace-project-oldest-first = { $value1 }/{ $value2 } için bekleyen { $value0 } iletileri (en eski önce):
cli-message-id = { "    " }id: { $value0 }
cli-message-for-session = { "    " }yalnızca { $value0 } oturumu bunu alabilir (pop)
cli-message-for-environment = { "    " }yalnızca { $value0 } ortamı bunu alabilir (pop)
cli-message-expires-at = { "    " }son kullanma: { $value0 }
cli-message-body-chars = { "    " }gövde: { $value0 } karakter
cli-message-broadcast = { "    " }yayın (broadcast): her oturum bunu bir kez alabilir
cli-message-broadcast-claimed = { "    " }yayın (broadcast): bunu zaten aldınız
cli-message-server-does-not-filter-claimable-mail = bu sunucu --claimable-only seçeneğini desteklemiyor; sunucuyu yükseltin veya bu bayrak olmadan listeleyin
cli-message-server-does-not-broadcast = bu sunucu --broadcast seçeneğini desteklemiyor ve { $value0 } iletisini tek bir oturumun alabileceği sıradan bir ileti olarak kuyruğa aldı; `ai-memory message cancel --id { $value0 }` ile geri çekin ve sunucuyu yükseltin
cli-message-server-does-not-address-session = bu sunucu --to-session seçeneğini desteklemiyor ve { $value0 } iletisini herhangi bir oturumun alabileceği bir ileti olarak kuyruğa aldı; `ai-memory message cancel --id { $value0 }` ile geri çekin ve sunucuyu yükseltin
cli-message-server-does-not-route-environment = bu sunucu --to-environment seçeneğini desteklemiyor ve { $value0 } iletisini herhangi bir ortamın alabileceği bir ileti olarak kuyruğa aldı; `ai-memory message cancel --id { $value0 }` ile geri çekin ve sunucuyu yükseltin
cli-message-invalid-expiry = --expires-at gelecekteki bir RFC 3339 zaman damgası veya YYYY-MM-DD tarihi olmalıdır
cli-message-unconfirmed-expiry = sunucu { $value0 } iletisini kuyruğa aldı ancak --expires-at seçeneğini onaylamadı. İleti süresiz olarak erişilebilir kalabilir. `ai-memory message cancel --id { $value0 }` ile geri çekin ve sunucuyu yükseltin
cli-message-no-pending-messages-in-workspace-project-s-inbox = { $value0 }/{ $value1 } gelen kutusunda bekleyen ileti yok.
cli-message-message-cancel-requires-exactly-one-of-id-message-id-or-all = message cancel tam olarak --id <MESSAGE_ID> veya --all seçeneklerinden birini gerektirir
cli-message-cancelled-message-in-workspace-project = { $value2 }/{ $value3 } içinde { $value0 } { $value1 ->
        [one] ileti
       *[other] ileti
    } iptal edildi.
cli-message-purge-none = En az { $value0 } { $value0 ->
        [one] gün
       *[other] gün
    } önce alınmış veya iptal edilmiş tamamlanmış ileti yok.
cli-message-purge-would-remove = En az { $value1 } { $value1 ->
        [one] gün
       *[other] gün
    } önce alınmış veya iptal edilmiş { $value0 } tamamlanmış { $value0 ->
        [one] ileti
       *[other] ileti
    } kaldırılacaktı (dry run).
cli-message-purge-removed = En az { $value1 } { $value1 ->
        [one] gün
       *[other] gün
    } önce alınmış veya iptal edilmiş { $value0 } tamamlanmış { $value0 ->
        [one] ileti
       *[other] ileti
    } kaldırıldı.
cli-message-purge-project = { "  " }{ $value0 }/{ $value1 }: { $value2 } kaldırıldı, { $value3 } korundu
cli-message-purge-last-message = { " " }(son ileti)
cli-message-purge-last-message-note = "son ileti" olarak işaretlenen bir proje bu temizlikten sonra hiç ileti tutmaz, bu nedenle iletiler artık onu zamanlanmış boş-proje temizliğinin dışında tutmaz.
cli-message-purge-confirm-hint = Hiçbir şey silinmedi. Bu iletileri silmek için --confirm ile yeniden çalıştırın.
cli-mod-ai-memory-scope-workspace-project-from = ai-memory: kapsam { $value0 }/{ $value1 } ({ $value2 }, kaynak: { $value3 })
cli-mod-project-candidate-does-not-exist = proje adayı mevcut değil: { $value0 }
cli-mod-could-not-derive-project-name-from = { $value0 } konumundan proje adı türetilemedi
cli-mod-ai-memory-workspace-declared-workspace-from = ai-memory: çalışma alanı { $value0 } (çalışma alanı kaynağı: { $value1 })
cli-mod-the-ai-memory-wrapper-at-local-bin-ai-memory-looks-stale-it-didn-t-pass-ai-m = ~/.local/bin/ai-memory konumundaki `ai-memory` sarmalayıcısı (wrapper) eski görünüyor (kapsayıcıya AI_MEMORY_HOST_CWD aktarmadı). Bu olmadan, hangi ana bilgisayar dizininden çalıştırırsanız çalıştırın her proje `default/work` içine düşer. README.md'de belgelendiği şekilde en son GitHub Release'den sağlama toplamı doğrulanmış sarmalayıcıyı yeniden kurun,{ "\u000A" }  (veya mevcut sarmalayıcınız bu komutu tanıyacak kadar güncelse `ai-memory upgrade` çalıştırın)
cli-mod-could-not-derive-project-name-from-cwd-pass-project-explicitly = CWD'den ({ $value0 }) proje adı türetilemedi; --project seçeneğini açıkça belirtin
cli-move-project-one-of-project-or-project-id-is-required = --project veya --project-id seçeneklerinden biri gereklidir
cli-move-project-move-project-moves-to-workspace-if-the-destination-has-no-same-named-project = move-project, { $value0 }/{ $value1 } projesini { $value2 } çalışma alanına taşır. Hedefte aynı adlı bir proje yoksa kayıpsız gerçek taşıma yapılır (yerinde yeniden damgalama — oturumlar, gözlemler ve geçmiş korunur). Zaten varsa, sayfalar kopyalanıp birleştirilir, ardından kaynak KALICI OLARAK TEMİZLENİR (PURGE). Her iki işlem de geri alınamaz.{ "\u000A" }Devam etmek için --confirm ile yeniden çalıştırın:{ "\u000A" }{ "\u000A" }  { $value3 }
cli-move-project-ai-memory-warning-warning = ai-memory: uyarı: { $value0 }
cli-move-project-ai-memory-project-moved-but-the-client-local-checkout-link-could-not-be-upda = ai-memory: proje taşındı, ancak istemci-yerel çalışma kopyası bağlantısı güncellenemedi ({ $value0 })
cli-move-project-moved-pages-pages-re-stamped-true-move-sessions-observations-and-history-pre = { $value0 }/{ $value1 } → { $value2 }/{ $value3 } taşındı: { $value4 } sayfa yeniden damgalandı (gerçek taşıma — oturumlar, gözlemler ve geçmiş korundu).
cli-move-project-moved-pages-pages-copied-merged-into-existing-project-tail = { $value0 }/{ $value1 } → { $value2 }/{ $value3 } taşındı: { $value4 } sayfa kopyalandı (mevcut projeyle birleştirildi){ $value5 }.
cli-move-project-warning-skipped-count-page-s-could-not-be-read-from-the-source-and-were-skip = Uyarı: { $value0 } sayfa kaynaktan okunamadı ve atlandı; kaynak TEMİZLENMEDİ. Düzeltip yeniden çalıştırın.
cli-move-project-path-conflict-s-source-page-kept-under-a-de-duplicated-path-both-versions-pr = { $value0 } yol çakışması — kaynak sayfa tekilleştirilmiş bir yol altında tutuldu (her iki sürüm de korundu):
cli-move-session-dry-run-nothing-was-written-re-run-with-confirm-to-apply = { "\u000A" }(dry run; hiçbir şey yazılmadı){ "\u000A" }Uygulamak için --confirm ile yeniden çalıştırın:{ "\u000A" }{ "\u000A" }  { $value0 }
cli-pending-writes-no-pending-writes = ({ $value0 }/{ $value1 } içinde bekleyen yazma işlemi yok)
cli-pending-writes-body = { "\u000A" }{ $value0 }{ "\u000A" }{ "\u000A" }--- gövde ---{ "\u000A" }{ $value1 }
cli-pending-writes-approved = ✓ { $value0 } onaylandı
cli-pending-writes-rejected = ✓ { $value0 } reddedildi
cli-profile-sets-profile-consume-false-so-this-project-does-not-take-the-profile = { $value0 } `[profile] consume = false` ayarladığı için bu proje profili almaz
cli-profile-workspace-project-sets-profile-consume-false-so-it-does-not-take-the-profile = { $value0 }/{ $value1 } `[profile] consume = false` ayarladığı için profili almaz
cli-profile-no-profile-entries-apply-to-workspace-project-nothing-written = { $value0 }/{ $value1 } için geçerli profil girdisi yok; hiçbir şey yazılmadı.
cli-profile-would-write-to-block = { $value0 } içine yazılacaktı:{ "\u000A" }{ "\u000A" }{ $value1 }
cli-profile-entr = { $value0 }: { $value1 } ({ $value2 } { $value3 ->
        [one] girdi
       *[other] girdi
    }{ $value4 })
cli-project-init-ai-memory-project-init-needs-an-interactive-terminal = `ai-memory project init` etkileşimli bir terminal gerektirir
cli-project-registry-ai-memory-could-not-read-the-checkout-binding-error-using-guarded-project-na = ai-memory: çalışma kopyası bağlaması okunamadı ({ $value0 }); korumalı proje adı çözümlemesi kullanılıyor
cli-project-registry-checkout-identity-changed-while-selecting-the-project-refusing-to-remember-a = proje seçilirken çalışma kopyası kimliği değişti; eski bir seçimi hatırlama reddediliyor
cli-project-registry-checkout-is-not-a-directory = çalışma kopyası bir dizin değil: { $value0 }
cli-project-registry-client-project-registry-exceeds-max-links-links = istemci proje kayıt defteri { $value0 } bağlantı sınırını aşıyor
cli-project-registry-client-project-registry-exceeds-the-byte-limit-keeping-the-previous-registry = istemci proje kayıt defteri bayt sınırını aşıyor; önceki kayıt defteri korunuyor
cli-purge-project-purge-project-is-destructive-and-irreversible-re-run-with-confirm-to-proceed = purge-project yıkıcı ve geri alınamaz bir işlemdir.{ "\u000A" }Devam etmek için --confirm ile yeniden çalıştırın:{ "\u000A" }{ "\u000A" }  { $value0 }
cli-purge-project-the-following-workstream-segment-directories-are-now-orphaned-under-data-dir = Aşağıdaki iş akışı segment dizinleri artık <data_dir>/raw/workstreams/ altında sahipsiz kalmıştır ve kaldırılabilir:
cli-purge-project-warning-wiki-file-s-could-not-be-removed-from-disk-db-rows-are-gone = Uyarı: { $value0 } wiki dosyası diskten kaldırılamadı (DB satırları silindi).
cli-purge-project-database-compacted-freed-bytes-reclaimed = Veritabanı sıkıştırıldı: serbest bırakılan baytlar geri kazanıldı.
cli-purge-project-note-this-was-a-logical-delete-the-project-is-unreachable-through-the-api-an = Not: bu mantıksal bir silme işlemiydi. Projeye API ve arama üzerinden erişilemez, ancak baytları yeniden yazılana kadar veritabanı dosyasında kalır. Bunları geri kazanmak için --compact ile yeniden çalıştırın (yavaştır) ve bunun neleri garanti edip etmediğini görmek için docs/lifecycle-ops.md dosyasına bakın.
cli-purge-session-session-id-session-id-is-not-a-uuid-pass-the-full-sessions-id-value-a-prefix = `--session-id { $value0 }` bir UUID değildir. Tam `sessions.id` değerini verin; bir önek veya workstream id eşleşmeyecektir.
cli-purge-session-purge-session-is-destructive-and-irreversible-re-run-with-confirm-to-proceed = purge-session yıkıcı ve geri alınamaz bir işlemdir.{ "\u000A" }Devam etmek için --confirm ile yeniden çalıştırın:{ "\u000A" }{ "\u000A" }  ai-memory purge-session --workspace { $value0 } --project { $value1 } --session-id { $value2 } --confirm
cli-purge-session-wiki-pages-removed = Kaldırılan wiki sayfaları:
cli-purge-session-warning-wiki-page-file-s-could-not-be-removed-from-disk-db-rows-are-gone = Uyarı: { $value0 } wiki sayfası dosyası diskten kaldırılamadı (DB satırları silindi).
cli-purge-session-note-this-was-a-logical-delete-the-session-is-unreachable-through-the-api-an = Not: bu mantıksal bir silme işlemiydi. Oturuma API ve arama üzerinden erişilemez, ancak baytları yeniden yazılana kadar veritabanı dosyasında kalır. Bunları geri kazanmak için --compact ile yeniden çalıştırın (yavaştır) ve bunun neleri garanti edip etmediğini görmek için `docs/` altına bakın.
cli-read-page-path-was-passed-empty-specify-the-wiki-page-path-to-read = --path boş geçildi; okunacak wiki sayfası yolunu belirtin
cli-read-page-search-query-was-passed-empty-specify-a-query-or-path-wiki-path = arama sorgusu boş geçildi; bir sorgu veya --path <wiki-path> belirtin
cli-read-page-provide-a-query-positional-or-path-wiki-path = bir sorgu (konumsal) veya --path <wiki-path> sağlayın
cli-reclaim-ledger-versions-no-superseded-ledger-versions-to-reclaim-nothing-written-by-the-pre-2-1-1-in = Geri kazanılacak yerini almış (superseded) günlük sürümü yok. 2.1.1 öncesi indeksleyici tarafından yazılmış hiçbir şey bu depoda kalmamış.
cli-reclaim-ledger-versions-would-delete-rows-superseded-version-s-of-the-hook-event-ledger-across-paths = { $value1 } günlük yolu genelinde { $value2 } sayfa gövdesi taşıyan kanca olay günlüğünün { $value0 } yerini almış sürümü silinecekti.
cli-reclaim-ledger-versions-drop-latest-each-ledger-s-live-row-would-go-too = { "  " }--drop-latest: her günlüğün canlı satırı da silinecekti.
cli-reclaim-ledger-versions-nothing-was-changed-to-apply = Hiçbir şey değiştirilmedi. Uygulamak için:
cli-reclaim-ledger-versions-deleted-rows-superseded-ledger-version-s-across-paths-ledger-path-s-carrying = { $value1 } günlük yolu genelinde { $value2 } sayfa gövdesi taşıyan { $value0 } yerini almış günlük sürümü silindi.
cli-reclaim-ledger-versions-each-ledger-s-live-row-was-dropped-as-well-drop-latest = { "  " }Her günlüğün canlı satırı da silindi (--drop-latest).
cli-reclaim-ledger-versions-reclaimed = { $value0 } geri kazanıldı ({ $value1 } → { $value2 }).
cli-reclaim-ledger-versions-the-bytes-are-free-pages-now-run-ai-memory-compact-confirm-to-return-them-to = Baytlar artık boş sayfalardır. Bunları dosya sistemine geri döndürmek için `ai-memory compact --confirm` çalıştırın.
cli-recovery-ai-memory-recovery-count-hook-event-s-were-dropped-recovery-remains-incomple = ai-memory: kurtarma: { $value0 } kanca olayı düşürüldü; tam olarak ilişkilendirilmiş bir transkript bunların yerini almadıkça kurtarma eksik kalır
cli-reindex-refusing-to-reindex-into-a-non-empty-sqlite-store-counts-ai-memory-reindex-r = boş olmayan bir SQLite deposuna ({ $value0 }) yeniden indeksleme reddediliyor. `ai-memory reindex` wiki dosyalarından temiz bir türetilmiş DB oluşturur; yerinde kirli indeks onarımı değildir. Sunucuyu durdurun, yedek alın, { $value1 } dosyasını taşıyın veya kaldırın, ardından reindex'i yeniden çalıştırın. Yalnızca DB'de bulunan durumlar (oturumlar, gözlemler, devirler, kullanıcılar, denetim satırları, gömmeler, sönüm sayaçları) markdown'dan yeniden oluşturulmaz.
cli-reindex-reindexed-pages-across-project-s-in-workspace-s-from = { $value3 } konumundan { $value2 } çalışma alanındaki { $value1 } projede { $value0 } sayfa yeniden indekslendi
cli-reindex-skipped-page-s-whose-path-differs-from-an-indexed-page-only-by-case-or-unico = yolu indekslenmiş bir sayfadan yalnızca büyük/küçük harf veya Unicode normalizasyonu ile ayrılan { $value0 } sayfa atlandı (macOS/Windows üzerinde bir arada bulunamazlar); günlük her çifti adlandırır
cli-rename-project-ai-memory-project-renamed-but-the-client-local-checkout-link-could-not-be-up = ai-memory: proje yeniden adlandırıldı, ancak istemci-yerel çalışma kopyası bağlantısı güncellenemedi ({ $value0 })
cli-rename-project-renamed-pages-now-under-the-new-name = { $value0 }/{ $value1 } → { $value2 }/{ $value3 } olarak yeniden adlandırıldı ({ $value4 } sayfa artık yeni ad altında).
cli-rename-workstream-to-was-passed-empty-specify-the-new-workstream-name = --to boş geçildi; yeni iş akışı adını belirtin
cli-rename-workstream-pass-from-name-or-workstream-id-id-to-choose-the-workstream-to-rename = yeniden adlandırılacak iş akışını seçmek için --from NAME veya --workstream-id ID geçin
cli-reorg-all-sessions-are-already-in-the-correct-per-cwd-project-nothing-to-do = Tüm oturumlar zaten cwd başına doğru projede; yapılacak bir şey yok.
cli-reorg-session-s-would-be-moved = { $value0 } oturum taşınacaktı:{ "\u000A" }
cli-reorg-table-header = { $value0 } { $value1 } cwd
cli-reorg-dry-run-omit-dry-run-to-apply = { "\u000A" }(dry-run; uygulamak için --dry-run seçeneğini kaldırın)
cli-reorg-reorg-complete = Yeniden düzenleme (reorg) tamamlandı:
cli-reorg-sessions-moved = { "  " }taşınan oturum:        { $value0 }
cli-reorg-observations-updated = { "  " }güncellenen gözlem:    { $value0 }
cli-reorg-pages-graveyarded = { "  " }arşivlenen sayfa:      { $value0 }
cli-reorg-distinct-new-projects = { "  " }farklı yeni proje:     { $value0 }
cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-no-local-transcri = ai-memory: { $value0 }/{ $value1 } için repair-backfill-timestamps: hiçbir yerel transkript okunabilir bir zaman damgası taşımıyordu (yerelde { $value2 } oturum tarandı, hiçbiri yakalanmadı); gönderilecek bir şey yok.
cli-repair-backfill-timestamps-ai-memory-repair-backfill-timestamps-for-workspace-project-total-repaired-se = ai-memory: { $value0 }/{ $value1 } için repair-backfill-timestamps: { $value2 } oturum { $value3 }, { $value4 } atlandı, { $value5 } yerel transkriptte okunabilir zaman damgası yoktu.
cli-repair-backfill-timestamps-sent-session-s-across-request-s-of-up-to-max-sessions-per-request-each-one-t = { "  " }{ $value0 } oturum, her biri en fazla { $value2 } oturumluk { $value1 } istek halinde gönderildi (istek başına bir işlem).
cli-repair-backfill-timestamps-skipped-reason-count = { "  " }atlandı ({ $value0 }): { $value1 }
cli-repair-backfill-timestamps-dry-run-nothing-was-written-re-run-with-confirm-to-apply-recorded-in-audit-l = { "  " }dry run: hiçbir şey yazılmadı. Uygulamak için --confirm ile yeniden çalıştırın (uygulandığında geri alınabilirlik dayanağı olan audit_log içine kaydedilir).
cli-reset-would-remove = { $value0 } kaldırılacaktı
cli-reset-dry-run-pass-confirm-to-wipe = (dry-run; sıfırlamak için --confirm geçin)
cli-restore-source-tarball-not-found = { $value0 } kaynak tarball'ı bulunamadı
cli-restore-restored = geri yüklendi: { $value0 } -> { $value1 }
cli-restore-restored-the-backup-s-config-toml = yedeğin config.toml dosyası geri yüklendi
cli-restore-kept-explicit-config = { $value0 } konumundaki açık yapılandırma korundu. Yedeğin kopyası { $value1 } konumundadır. Bir yapılandırma komut çalıştırıp verileri yönlendirebileceği için benimsemeden önce inceleyin.
cli-restore-explicit-config-pepper-mismatch = Yedeğin API anahtarları farklı bir pepper gerektirdiği için geri yükleme veri değişiminden önce durduruldu. Yeniden denemeden önce { $value0 } konumundaki açık yapılandırmada veya AI_MEMORY_AUTH__TOKEN_PEPPER üzerinden özgün [auth].token_pepper değerini ayarlayın.
cli-restore-reading-backup-config = yedeğin config.toml dosyası okunuyor
cli-restore-backup-config-invalid-toml = yedeğin config.toml dosyası geçerli TOML değil; canlı veriler değiştirilmedi
cli-restore-kept-the-live-config-toml-the-backup-s-copy-is-at-a-config-can-run-commands = canlı config.toml korundu; yedeğin kopyası { $value0 } konumundadır. Bir yapılandırma komut çalıştırıp verileri yönlendirebilir: benimsemeden önce inceleyin veya yerinde geri yüklemek için --with-config ile yeniden çalıştırın.
cli-restore-page-path-was-passed-empty-specify-the-wiki-page-path-to-restore = --path boş geçildi; geri yüklenecek wiki sayfası yolunu belirtin
cli-restore-page-restored-under-from-page-id = { $value0 }, { $value3 } kaynağından { $value1 }/{ $value2 } altına geri yüklendi (page_id={ $value4 })
cli-restore-page-pre-restore-checkpoint-pre = geri yükleme öncesi kontrol noktası: { $value0 }
cli-restore-page-restore-checkpoint-cp = geri yükleme kontrol noktası: { $value0 }
cli-resume-ai-memory-resume-needs-a-terminal-use-ai-memory-workstreams-to-list-a-checko = `ai-memory resume` bir terminal gerektirir; betiklerde bir çalışma kopyasını listelemek için `ai-memory workstreams` kullanın
cli-resume-resuming-workstream-with-harness-in-at = '{ $value0 }' iş akışı '{ $value1 }' aracıyla { $value2 } konumunda ({ $value3 }) sürdürülüyor
cli-resume-current-checkout-belongs-to-not-workspace = geçerli çalışma kopyası '{ $value1 }' çalışma alanına değil, { $value0 } alanına ait
cli-resume-no-managed-workstreams-for-the-current-checkout-launch-one-here-with-ai-memo = geçerli çalışma kopyası ({ $value0 }) için yönetilen iş akışı yok; önce burada `ai-memory run <harness>` ile bir tane başlatın
cli-resume-skipping-current-checkout = geçerli çalışma kopyası atlanıyor: { $value0 }
cli-resume-skipping-could-not-list-managed-workstreams = { $value0 } atlanıyor: yönetilen iş akışları listelenemedi ({ $value1 })
cli-resume-no-managed-workstreams-are-available-detail-launch-one-with-ai-memory-run-ha = kullanılabilir yönetilen iş akışı yok ({ $value0 }); önce `ai-memory run <harness>` ile bir tane başlatın
cli-service-host-service-host-is-the-windows-logon-entry-s-launcher-on-this-platform-ai-memor = `service-host` Windows oturum açma girdisinin başlatıcısıdır; bu platformda `ai-memory setup` bunun yerine bir systemd kullanıcı birimi veya LaunchAgent kurar
cli-setup-init = { "\u000A" }== init
cli-setup-config = config: { $value0 } { $value1 }
cli-setup-service = { "\u000A" }== service
cli-setup-service-reason = service: { $value0 }
cli-setup-service-2 = service: { $value0 } { $value1 }
cli-setup-self-check = { "\u000A" }== self-check
cli-setup-auth-none-loopback-run-ai-memory-auth-enable-to-require-a-bearer-token = auth: yok (loopback); bearer token zorunlu kılmak için `ai-memory auth enable` çalıştırın
cli-setup-auth-bearer-token-owner-only-file-never-printed = auth: bearer token (yalnızca sahibe okunabilir dosya; asla yazdırılmaz)
cli-setup-problem-problem = sorun: { $value0 }
cli-setup-setup-finished-with-problem-s-fix-them-and-re-run-ai-memory-setup = kurulum { $value0 } sorunla tamamlandı; bunları düzeltip `ai-memory setup` komutunu yeniden çalıştırın
cli-setup-plugin-is-enabled-leaving-the-settings-file-hooks-mcp-entry-and-skills-alone = eklenti: { $value0 } etkin; ayar dosyasındaki kancalara, MCP girdisine ve becerilere (skills) dokunulmuyor (yine de eklemek için `ai-memory install-hooks --agent { $value1 } --apply` çalıştırın)
cli-setup-mcp-keeping-the-existing-session-aware-entry = mcp: mevcut oturum-duyarlı girdi korunuyor
cli-setup-healthz-ok-healthz = healthz: ok ({ $value0 })
cli-setup-memory-status-ok = memory_status: ok
cli-setup-memory-status-reported-an-error = memory_status bir hata bildirdi
cli-setup-agent-setup-agent-agent-opencode-requires-opencode-dialect-v1-v2-because-a-contain = setup-agent --agent opencode, kapsayıcı ana makine çalıştırılabilir dosyasını inceleyemediği için --opencode-dialect v1|v2 gerektirir
cli-setup-agent-opencode-dialect-cannot-be-combined-with-the-force-v2-opencode2-compatibilit = --opencode-dialect, zorla-V2 opencode2 uyumluluk takma adıyla birleştirilemez
cli-setup-agent-opencode-dialect-is-valid-only-with-agent-opencode-not = --opencode-dialect yalnızca --agent opencode ile geçerlidir, { $value0 } ile değil
cli-setup-agent-cline-discovers-generated-hook-files-in-the-host-user-s-hook-directory-run-a = Cline üretilen kanca dosyalarını ana bilgisayar kullanıcısının kanca dizininde keşfeder; o ana bilgisayarda `ai-memory install-hooks --agent cline --apply` çalıştırın
cli-setup-agent-internal-generated-integration-should-have-returned-before-staging-hooks = dahili: üretilen entegrasyon kancalar hazırlanmadan önce dönmeliydi
cli-setup-agent-ai-memory-setup-agent-emits-shell-powershell-hook-bundles-for-agent-sub-thes = [ai-memory] setup-agent { $value0 } için kabuk/PowerShell kanca paketleri üretir; bu uzak/uyumluluk paketleri capture-policy capability v1'i zorunlu kılmaz. İlke zorlaması gerektiğinde bunun yerine yerel doğal (native) kancalar kurun.
cli-setup-agent-empty-hook-bundle = { $value0 } içinde kanca betiği bulunamadı. Paketi kontrol edin veya --source <dir> verin.
cli-setup-agent-extracted-copied-hook-script-s-from-to = ✓ { $value1 } konumundan { $value2 } konumuna { $value0 } kanca betiği çıkarıldı
cli-setup-agent-internal-generated-integration-should-have-returned-before-emitting-staged-h = dahili: üretilen entegrasyon hazırlanmış kancalar yayımlanmadan önce dönmeliydi
cli-setup-agent-label-uses-a-typescript-extension-plugin-not-extracted-shell-scripts = # { $value0 } çıkarılmış kabuk betikleri değil, bir TypeScript uzantısı/eklentisi kullanır.
cli-setup-agent-capture-policy-capability-v1-requires-a-freshly-generated-integration-re-run = # capture-policy capability v1 yeni üretilmiş bir entegrasyon gerektirir; yükseltmelerden sonra --apply'ı yeniden çalıştırın.
cli-setup-agent-legacy-shell-powershell-and-remote-only-paths-are-unsupported-compatibility = # Eski kabuk/PowerShell ve yalnızca-uzak yolları desteklenmeyen uyumluluk modlarıdır.
cli-setup-agent-install-it-directly-instead = # Bunun yerine doğrudan kurun:
cli-setup-agent-server-url = { "  " }--server-url { $value0 } \
cli-setup-agent-auth-token-token = { "  " }--auth-token <token>
cli-setup-agent-server-url-2 = { "  " }--server-url { $value0 }
cli-setup-agent-add-auth-token-token-if-the-server-requires-bearer-auth = { "  " }# sunucu bearer auth gerektiriyorsa --auth-token <token> ekleyin
cli-setup-agent-mcp-tools-come-through-the-same-generated-pi-bridge-extension-no-native-mcp = MCP araçları aynı üretilen Pi köprü uzantısı üzerinden gelir; yerel mcp.json yazılmaz.
cli-setup-agent-also-run-ai-memory-install-mcp-client-mcp-client-to-wire-mcp-separately = Ayrıca MCP'yi ayrı bağlamak için `ai-memory install-mcp --client { $value0 }` çalıştırın.
cli-show-json-only-lists-launch-options-do-not-combine-it-with-launch-arguments = --json yalnızca başlatma seçeneklerini listeler; bunu başlatma argümanlarıyla birleştirmeyin
cli-show-ai-memory-show-needs-a-terminal-use-ai-memory-show-json-to-list-choices-in-s = `ai-memory show` bir terminal gerektirir; betiklerde seçimleri listelemek için `ai-memory show --json` kullanın
cli-show-no-supported-managed-harness-was-found-in-path-looked-for = PATH içinde desteklenen yönetilen bir araç (harness) bulunamadı (arananlar: { $value0 })
cli-show-ai-memory-server-project-listing-unavailable-using-client-local-links-and-sc = ai-memory: sunucu proje listesi kullanılamıyor ({ $value0 }); istemci-yerel bağlantılar ve tarama sonuçları kullanılıyor
cli-show-ai-memory-client-project-registry-unavailable-using-scan-results = ai-memory: istemci proje kayıt defteri kullanılamıyor ({ $value0 }); tarama sonuçları kullanılıyor
cli-show-ai-memory-ignored-stale-client-project-link = ai-memory: eski istemci proje bağlantısı yoksayıldı { $value0 }/{ $value1 } ({ $value2 })
cli-show-ai-memory-ignored-additional-stale-client-project-links = ai-memory: { $value0 } ek eski istemci proje bağlantısı yoksayıldı
cli-show-checkout-scope-changed-after-it-was-listed-expected-found-rerun-ai-memory-sh = çalışma kopyası kapsamı listelendikten sonra değişti: beklenen { $value0 }/{ $value1 }, bulunan { $value2 }/{ $value3 }; `ai-memory show` komutunu yeniden çalıştırın
cli-uninstall-would-run-program = `{ $value0 } { $value1 }` çalıştırılacaktı
cli-uninstall-note-run-ai-memory-uninstall-only-hooks-apply-inside-every-other-checkout-th = not: `install-hooks --scope project` kullanan diğer tüm çalışma kopyalarının içinde `ai-memory uninstall --only hooks --apply` çalıştırın; onların .claude/settings.local.json dosyası bu ikili dosyayı ve veri dizinini çağırmaya devam eder.
cli-uninstall-would-purge = { $value0 } kalıcı olarak silinecekti
cli-uninstall-dry-run-pass-apply-to-remove = (dry-run; kaldırmak için --apply geçin)
cli-uninstall-proceed-with-removal-y-n = Kaldırma işlemine devam edilsin mi? [y/N]{ " " }
cli-uninstall-aborted = iptal edildi.
cli-uninstall-purged = ✓ { $value0 } kalıcı olarak silindi
cli-upgrade-upgraded-to-tag = ✓ { $value0 } sürümüne yükseltildi
cli-upgrade-no-staged-hook-scripts-found-at = → { $value0 } konumunda hazırlanmış kanca betiği bulunamadı
cli-upgrade-nothing-to-refresh-install-hooks-hasn-t-been-run-with-apply-yet = { "  " }(yenilenecek bir şey yok — install-hooks henüz --apply ile çalıştırılmamış)
cli-upgrade-no-staged-agent-dirs-found-under = → { $value0 } altında hazırlanmış ajan dizini bulunamadı
cli-upgrade-skipping-generated-name-integration-err = { "  " }(üretilen { $value0 } entegrasyonu atlanıyor — { $value1 })
cli-upgrade-refreshing-generated-name-integration = → üretilen { $value0 } entegrasyonu yenileniyor
cli-upgrade-skipped-err-re-run-ai-memory-install-hooks-agent-name-apply = { "      " }(atlandı — { $value0 }; `ai-memory install-hooks --agent { $value1 } --apply` komutunu yeniden çalıştırın)
cli-upgrade-updating-the-ai-memory-claude-code-plugin = → ai-memory Claude Code eklentisi güncelleniyor
cli-upgrade-the-ai-memory-codex-plugin-is-installed-run-codex-plugin-marketplace-upgrade = → ai-memory Codex eklentisi kurulu: güncellemek için `codex plugin marketplace upgrade ai-memory` ve `codex plugin add { $value0 }` çalıştırın
cli-upgrade-refreshing-staged-hook-scripts-for = → hazırlanmış kanca betikleri şunun için yenileniyor: { $value0 }
cli-upgrade-claude-connection-not-recovered = Satır içi kimlik bilgileri olmayan tek bir doğal (native) uç nokta kurtarılamadığı için Claude Code kanca ayarları korundu. Özgün bağlantı seçenekleriyle `ai-memory install-hooks --agent claude-code --apply` komutunu yeniden çalıştırın.
cli-upgrade-no-ai-memory-hooks-in-skipping-the-user-level-re-apply-the-staged-scripts-ar = { "    " }({ $value0 } içinde ai-memory kancası yok — kullanıcı düzeyinde yeniden uygulama atlanıyor; hazırlanmış betikler yenilendi, ancak `--scope project` dosyaları yeniden yazılmadı: kanca-komutu değişikliklerini almak için bu tür her çalışma kopyasında `ai-memory install-hooks --agent { $value1 } --scope project --apply` komutunu yeniden çalıştırın)
cli-upgrade-restaged = { "    " }{ $value0 } yeniden hazırlandı
cli-upgrade-skipped-err-re-run-ai-memory-install-hooks-agent-name-scope-project-apply-in = { "      " }(atlandı — { $value0 }; her çalışma kopyasında `ai-memory install-hooks --agent { $value1 } --scope project --apply` komutunu yeniden çalıştırın)
cli-upgrade-skipped-err-re-run-with-the-same-server-url-auth-token-used-originally = { "      " }(atlandı — { $value0 }; başlangıçta kullanılan aynı --server-url / --auth-token ile yeniden çalıştırın)
cli-upgrade-note-ai-memory-server-url-looks-remote-this-upgrade-refreshed-only-the-local = not: AI_MEMORY_SERVER_URL={ $value0 } uzak görünüyor — bu yükseltme yalnızca yerel ikili dosyayı ve kancaları yeniledi; uzak sunucuyu ayrıca yeniden dağıtın
cli-workstream-search-no-matching-managed-workstream-events = Eşleşen yönetilen iş akışı olayı yok.
cli-workstream-search-event = ## Olay { $value0 } | { $value1 } | { $value2 }
cli-workstream-search-source-record = Kaynak kayıt: { $value0 }
cli-workstream-search-provenance = Köken (Provenance): { $value0 }
cli-workstreams-warning-the-ai-memory-server-ignored-workstream-pagination-showing-its-first = uyarı: ai-memory sunucusu iş akışı sayfalamasını yoksaydı; ilk { $value0 } iş akışı gösteriliyor. Hepsini listelemek için sunucuyu yükseltin.
cli-write-page-path-was-passed-empty-specify-the-wiki-page-path-to-write = --path boş geçildi; yazılacak wiki sayfası yolunu belirtin
cli-write-page-wrote-page-id-under = ✓ { $value0 } yazıldı (page_id={ $value1 }), konum: { $value2 }/{ $value3 }
cli-write-page-allow-text-kept = --allow-text tarafından sansürden korundu: { $value0 } ×{ $value1 }
cli-write-page-allow-text-not-applied = uyarı: sunucu --allow-text seçeneğini uygulamadı (bu seçenekten daha eski), bu nedenle bu sayfa her zamanki gibi sansürlendi
cli-install-hooks-scope-project-is-only-supported-for-agent-claude-code-ai-memory-writes-no-pr = `--scope project` yalnızca `--agent claude-code` ve `--agent cline` için desteklenir; ai-memory { $value0 } için proje-yerel kanca dosyası yazmaz
cli-install-hooks-ai-memory-warning-could-not-persist-the-hook-auth-token-under-e-the-token-co = [ai-memory] uyarı: kanca kimlik doğrulama token'ı { $value0 } altına kaydedilemedi ({ $value1 }). Token [auth].bearer_token_file kaynağından gelir ve asla bir ajan yapılandırmasına gömülmez; bu nedenle veri dizini yazılabilir olana ve `install-hooks --apply` yeniden çalıştırılana kadar bu kancalar kimlik doğrulaması yapmayacaktır.
cli-install-hooks-ai-memory-warning-could-not-persist-the-hook-auth-token-under-e-embedding-it = [ai-memory] uyarı: kanca kimlik doğrulama token'ı { $value0 } altına kaydedilemedi ({ $value1 }); yakalamanın çalışmaya devam etmesi için bunun yerine işlenmiş kanca yapılandırmasına gömülüyor. Token bu durumda o dosyada / süreç argv içinde okunabilir olur. Dışarıda tutmak için (önerilen), yazılabilir bir ana bilgisayar veri dizini ile — örn. docker sarmalayıcısı için `AI_MEMORY_DATA_DIR=$HOME/.local/share/ai-memory` — veya yerel bir `ai-memory` ikili dosyasıyla kurun.
cli-install-hooks-ai-memory-hooks-installing-for-user-user = [ai-memory] kancalar şu kullanıcı için kuruluyor: { $value0 }
cli-install-hooks-ai-memory-capture-policy-capability-v1-enforced-by-this-selected-integration = [ai-memory] capture-policy capability v1 seçilen bu entegrasyon tarafından zorlanıyor; mevcut kurulumları yenilemek için --apply'ı yeniden çalıştırın.
cli-install-hooks-ai-memory-selected-shell-powershell-compatibility-path-does-not-enforce-capt = [ai-memory] seçilen kabuk/PowerShell uyumluluk yolu capture-policy v1'i zorlamaz; doğal (native) bir platform seçimi veya üretilmiş entegrasyon kullanın.
cli-install-hooks-capture-assistant-requires-agent-claude-code-codex-or-opencode2-on-a-native = --capture-assistant, doğal (native) bir kanca platformunda (PosixNative/WindowsNative) --agent claude-code, codex, opencode2, antigravity-cli, junie, omp veya pi gerektirir. Geçerli seçim, etkinleşmenin gerçekleşemeyeceği betik yedeğini veya farklı bir ajanı kullanıyor. --capture-assistant seçeneğini kaldırın veya desteklenen bir doğal kuruluma geçin.
cli-install-hooks-no-capture-prompts-and-capture-prompts-require-agent-claude-code-other-agent = --no-capture-prompts ve --capture-prompts, --agent claude-code gerektirir. Diğer ajanlar devir (handoff) bağlamını iletmek için kendi istem kancasını kullanabilir, bu nedenle kaldırmak ajanlar arası sürekliliği bozabilir.
cli-install-hooks-claude-interrupt-skipped = [ai-memory] not: Claude Code { $value0 }, Interrupt kanca olayını (2.1.335 sürümünde eklendi) bilmiyor, bu nedenle dışarıda bırakıldı. Eklemek için Claude Code'u güncelledikten sonra bu komutu yeniden çalıştırın.
cli-install-hooks-capture-mode-capture-mode = yakalama modu: { $value0 }
cli-install-hooks-repositories-without-a-ai-memory-toml-marker-emit-no-lifecycle-events = { "  " }.ai-memory.toml işaretçisi olmayan depolar yaşam döngüsü olayı yayımlamaz
cli-install-hooks-warning-this-install-uses-script-hooks-which-post-directly-and-cannot-enforc = { "  " }UYARI: bu kurulum doğrudan POST gönderen ve modu zorlayamayan betik kancalarını kullanır. İzin listesi (allowlist) saklanır ancak burada YÜRÜRLÜKTE DEĞİLDİR.
cli-api-key-creating-api-credential = API kimlik bilgisi oluşturuluyor
cli-api-key-listing-api-credentials = API kimlik bilgileri listeleniyor
cli-api-key-no-api-credentials = (API kimlik bilgisi yok)
cli-api-key-rotating-api-credential = API kimlik bilgisi yenileniyor (rotate)
cli-api-key-revoking-api-credential = API kimlik bilgisi iptal ediliyor
cli-api-key-revoked-api-key = ✓ '{ $value0 }' API anahtarı iptal edildi
cli-api-key-verb-api-key-store-this-token-now-it-will-not-be-shown-again = ✓ { $value0 } API anahtarı '{ $value1 }' ({ $value2 }){ "\u000A" }{ "\u000A" }Bu token'ı şimdi saklayın — bir daha GÖSTERİLMEYECEKTİR.
cli-auth-issuer-is-required-for-auth-login-oidc-device = `auth login oidc-device` için --issuer gereklidir
cli-auth-client-id-is-required-for-auth-login-oidc-device = `auth login oidc-device` için --client-id gereklidir
cli-auth-enable-auth-already-required-by-ai-memory-auth-token-or-auth-bearer-token-nothing-c = auth: zaten AI_MEMORY_AUTH_TOKEN veya [auth].bearer_token tarafından zorunlu kılınıyor; hiçbir şey değiştirilmedi.
cli-auth-enable-auth-bearer-token-at-owner-only = auth: bearer token { $value0 }, konum: { $value1 } (yalnızca sahibe okunabilir)
cli-auth-enable-hooks-given-the-token-through-the-hook-credential-files = kancalar: token kanca kimlik bilgisi dosyaları aracılığıyla verildi
cli-auth-enable-hooks-already-use-the-token = kancalar: token'ı zaten kullanıyor
cli-auth-enable-hooks-another-credential-is-stored-for-them-and-was-kept-re-run-ai-memory-in = kancalar: onlar için başka bir kimlik bilgisi saklanmış ve korundu; onları bu token'a geçirmek için `ai-memory install-hooks --agent <agent> --apply` komutunu yeniden çalıştırın
cli-auth-enable-mcp-client-re-registered-in-so-it-reads-the-token-without-holding-it = mcp { $value0 }: token'ı tutmadan okuması için { $value1 } içinde yeniden kaydedildi
cli-auth-enable-mcp-client-targets-url-another-server-left-unchanged = mcp { $value0 }: başka bir sunucuyu ({ $value1 }) hedefliyor; değiştirilmeden bırakıldı
cli-auth-enable-mcp-client-needs-a-manual-change-reason = mcp { $value0 }: elle değişiklik gerektiriyor: { $value1 }
cli-auth-enable-restart-the-ai-memory-server-for-it-to-require-the-token = Token'ı zorunlu kılması için ai-memory sunucusunu yeniden başlatın.
cli-auto-improve-staged-auto-improve-run-for-manual-approval = Elle onay için { $value0 } auto-improve çalıştırması hazırlandı
cli-auto-improve-auto-approved-auto-improve-run = { $value0 } auto-improve çalıştırması otomatik onaylandı
cli-auto-improve-approval-policy = Onay ilkesi: { $value0 }
cli-auto-improve-page = { "  " }- { $value0 } [{ $value1 }] sayfa { $value2 } ({ $value3 })
cli-auto-improve-report-auto-improve-telemetry-for-project = { "\u000A" }{ $value0 } için auto-improve telemetrisi{ "\u000A" }
cli-auto-improve-report-summary = Özet: { $value0 }
cli-auto-improve-report-terminal-denominator = Sonuç paydası: { $value0 }
cli-auto-improve-report-rates-approved-1-rejected-1-conflict-1-failed-1 = Oranlar: onaylanan %{ $value0 }, reddedilen %{ $value1 }, çakışma %{ $value2 }, başarısız %{ $value3 }
cli-auto-improve-report-runs-with-learning-proposals = Çalıştırmalar: { $value0 } (öğrenme önerisi içeren { $value1 })
cli-auto-improve-report-top-targets = En sık hedefler:
cli-auto-improve-report-findings = Bulgular: { $value0 }
cli-auto-improve-report-more = { "  " }... { $value0 } tane daha
cli-backfill-locating-the-local-harness-session-stores = yerel araç (harness) oturum depoları bulunuyor
cli-backfill-ai-memory-session-skipped-skipped-oversized-transcript-record-s-the-rest-was = ai-memory: { $value0 } oturumu { $value1 }: aşırı büyük { $value2 } transkript kaydı atlandı; geri kalanı içe aktarıldı
cli-backfill-ai-memory-capture-mode-is-allowlist-and-this-checkout-has-no-ai-memory-toml = ai-memory: yakalama modu allowlist ve bu çalışma kopyasında katılımı seçen bir .ai-memory.toml işaretçisi yok (veya işaretçisi okunamıyor) — { $value0 }/{ $value1 } için geriye dönük aktarılacak bir şey yok.
cli-backfill-ai-memory-already-has-captured-sessions-nothing-to-backfill-use-force-to-imp = ai-memory: { $value0 }/{ $value1 } zaten yakalanmış oturumlara sahip — geriye dönük aktarılacak bir şey yok (yine de içe aktarmak için --force kullanın).
cli-backfill-ai-memory-would-import-local-session-s-into-dry-run = ai-memory: { $value0 } yerel oturum { $value1 }/{ $value2 } içine aktarılacaktı (dry run).
cli-backfill-ai-memory-no-local-session-history-found-to-backfill-for = ai-memory: { $value0 }/{ $value1 } için geriye dönük aktarılacak yerel oturum geçmişi bulunamadı.
cli-backup-requesting-backup-from-server = sunucudan yedek isteniyor
cli-archive-download-reading-signature = indirilen arşiv imzası okunuyor
cli-archive-download-not-gzip = sunucu yanıtı bir gzip imzasıyla başlamıyor
cli-archive-download-corrupt-gzip = indirilen arşiv geçerli bir gzip akışı değil (bozuk veya kesilmiş); önceki arşiv yerinde bırakıldı
cli-backup-agents-locating-user-home-directory = kullanıcı ev dizini bulunuyor
cli-backup-agents-locating-current-working-directory = geçerli çalışma dizini bulunuyor
cli-backup-agents-no-ai-agent-assets-detected-for-backup = Yedekleme için hiçbir AI ajanı varlığı algılanmadı.
cli-backup-agents-reopening-temporary-agent-archive = geçici ajan arşivi yeniden açılıyor
cli-backup-agents-syncing-temporary-agent-archive = geçici ajan arşivi eşitleniyor
cli-backup-agents-backed-up-agent-assets-to = ✓ { $value0 } ajan varlığı { $value1 } konumuna yedeklendi ({ $value2 })
cli-backup-agents-warning-secrets-were-included-without-sanitization-archive-mode-is-0600-on-u = ⚠️  Uyarı: Gizli bilgiler temizlenmeden (sanitization) dahil edildi. Arşiv modu Unix üzerinde 0600'dır; diğer platformlarda dosyayı koruyun.
cli-backup-agents-found-assets-across-ai-agents-dry-run = AI ajanları genelinde { $value0 } varlık bulundu (dry-run):
cli-bootstrap-getting-cwd-for-bootstrap-no-git-repo-falling-back-to = önyükleme için CWD alınıyor (git deposu yok, . konumuna düşülüyor)
cli-bootstrap-kind-complete-for-workspace-project = { "\u000A" }{ $value1 }/{ $value2 } için { $value0 } tamamlandı{ "\u000A" }
cli-bootstrap-sources-loaded-into-the-llm = LLM'e yüklenen kaynaklar:
cli-bootstrap-git-commit-summar = { "  " }- { $value0 } git commit { $value1 ->
        [one] özeti
       *[other] özeti
    }
cli-bootstrap-readme = { "  " }- README
cli-bootstrap-doc-file-under-docs = { "  " }- { $value0 } belge { $value1 ->
        [one] dosyası
       *[other] dosyası
    } (docs/ altında)
cli-bootstrap-rust-module-header = { "  " }- { $value0 } Rust modül { $value1 ->
        [one] başlığı
       *[other] başlığı
    }
cli-bootstrap-project-rules-file-claude-md-agents-md = { "  " }- { $value0 } proje-kuralları { $value1 ->
        [one] dosyası
       *[other] dosyası
    } (CLAUDE.md / AGENTS.md / ...)
cli-bootstrap-input-tokens-estimated = { "  " }-> ~{ $value0 } girdi token'ı tahmin edildi{ $value1 }
cli-bootstrap-sequential-llm-chunk = { "  " }-> { $value0 } sıralı LLM { $value1 ->
        [one] parçası
       *[other] parçası
    }
cli-bootstrap-dry-run-no-llm-call-no-pages-written = { "\u000A" }(dry-run -- LLM çağrısı yok, sayfa yazılmadı)
cli-bootstrap-generated-wiki-page = { "\u000A" }{ $value0 } wiki { $value1 ->
        [one] sayfası
       *[other] sayfası
    } üretildi:
cli-bootstrap-rationale = { "\u000A" }Gerekçe: { $value0 }
cli-bootstrap-what-ai-memory-knows-now-only-the-sources-listed-above-not-every-file-in-you = { "\u000A" }ai-memory şu anda ne biliyor{ "\u000A" }  Yalnızca yukarıda listelenen kaynakları. Projenizdeki her dosyayı DEĞİL,{ "\u000A" }  proje başlangıcından beri her commit'i DEĞİL, çalışma zamanı davranışını veya{ "\u000A" }  test günlüklerini DEĞİL. Claude Code (veya başka bir MCP ajanı) kullandıkça{ "\u000A" }  yaşam döngüsü kancaları gerçek iş akışınızı otomatik olarak yakalayacaktır{ "\u000A" }  ve pekiştirme (consolidation) zamanla wiki'yi iyileştirecektir.
cli-curator-curator-dry-run-for-project = { "\u000A" }{ $value0 } için küratör dry-run çalıştırması{ "\u000A" }
cli-delete-page-deleting-page-via-server = sayfa sunucu üzerinden siliniyor
cli-doctor-machine-identity-is-unavailable-showing-capture-coverage-only = Makine kimliği kullanılamıyor; yalnızca yakalama kapsamı gösteriliyor.
cli-doctor-muse-hooks-mcp-entry = { "  " }muse: { $value0 } (kancalar { $value1 }, MCP girdisi { $value2 }){ "\u000A" }
cli-doctor-has-both-mcpservers-and-mcp-servers-so-muse-ignores-every-mcp-server-move-th = ⚠ { $value0 } hem `mcpServers` hem de `mcp_servers` içeriyor, bu nedenle Muse tüm MCP sunucularını yoksayar. Sunucuları iki eşlemden birine taşıyın.{ "\u000A" }
cli-doctor-has-no-schema-version-so-every-muse-command-fails-at-startup-add-schema-vers = ⚠ { $value0 } içinde "schema_version" yok, bu nedenle her muse komutu başlangıçta başarısız olur. "schema_version": 1 ekleyin.{ "\u000A" }
cli-doctor-plugin-plugin-id-for-agent = { "  " }eklenti: { $value2 } için { $value0 } { $value1 } ({ $value3 }){ "\u000A" }
cli-doctor-the-agent-plugin-is-version-but-this-binary-is-run-ai-memory-upgrade-it-upda = ⚠ { $value0 } eklentisi { $value1 } sürümünde ancak bu ikili dosya { $value2 }. `ai-memory upgrade` çalıştırın (Claude Code eklentisini de günceller) veya { $value3 } içinde eklentiyi güncelleyin.{ "\u000A" }
cli-doctor-agent-also-has-ai-memory-settings-file-hooks-in-consequence-keep-one-remove = ⚠ { $value0 } ayrıca { $value1 } içinde ai-memory ayar-dosyası kancalarına sahip. { $value2 }. Birini tutun: o dosyadan ai-memory girdilerini kaldırın veya `{ $value3 }` çalıştırın.{ "\u000A" }
cli-doctor-hook-events-have-no-bounded-timeout-in-value1-run-value2-to-add-one = ⚠ Sınırlı zaman aşımı olmayan Claude Code kanca olayları: { $value1 } içinde { $value0 }. Kaynak sıkıntısı çeken bir ana bilgisayar, araç çağrısını aracın (harness) varsayılan süresi boyunca bekletebilir. Eklemek için `{ $value2 }` çalıştırın.{ "\u000A" }
cli-doctor-the-ai-memory-routing-skills-are-installed-in-as-well-as-in-the-plugin-so-ag = ⚠ ai-memory yönlendirme becerileri (skills) eklentinin yanı sıra { $value0 } konumunda da kurulu, bu nedenle { $value1 } her iki kopyayı da yükler. Birini tutun: `ai-memory uninstall --only skills --apply` kurulu olanları kaldırır.{ "\u000A" }
cli-doctor-an-ai-memory-mcp-server-is-registered-in-as-well-as-by-the-plugin-so-agent-l = ⚠ Bir ai-memory MCP sunucusu eklentinin yanı sıra { $value0 } içine de kaydedilmiş, bu nedenle { $value1 } bellek araçlarını iki kez listeler. Birini tutun.{ "\u000A" }
cli-doctor-setting-is-set-in-your-claude-code-settings-the-plugin-s-hooks-do-not-run-an = ⚠ Claude Code ayarlarınızda { $value0 } ayarlı: eklentinin kancaları çalışmaz ve oturumlar yakalanmaz.{ "\u000A" }
cli-doctor-codex-skips-of-the-plugin-s-hooks-untrusted-or-modified-open-codex-run-hooks = ⚠ Codex eklentinin kancalarından { $value0 } tanesini atlıyor (güvenilmemiş veya değiştirilmiş). Codex'i açın, /hooks çalıştırın ve onlara güvenin; o zamana kadar Codex oturumları yakalanmaz.{ "\u000A" }
cli-doctor-the-server-at-did-not-answer-hook-events-are-being-spooled-locally = ⚠ { $value0 } adresindeki sunucu yanıt vermedi. Kanca olayları yerel olarak kuyruklanıyor (spool).{ "\u000A" }
cli-doctor-the-hook-spool-is-full-events-oldest-newly-captured-events-are-dropped-until = ⚠ Kanca kuyruğu (spool) dolu ({ $value0 } olay, en eski { $value1 }): yer açılana kadar yeni yakalanan olaylar düşürülüyor.{ "\u000A" }
cli-doctor-hook-spool-event-s-waiting-for-the-server-oldest = { "  " }kanca kuyruğu: { $value0 } olay sunucuyu bekliyor (en eski { $value1 }).{ "\u000A" }
cli-doctor-shared-data-dir = ⚠ { $path } diğer hesaplar tarafından yazılabilir durumda (mod { $mode }): başka bir yerel hesap altındaki kanca kuyruğunu değiştirebilir ve girdilerin taşıdığı bearer token'ı okuyabilir.{ "\u000A" }
cli-doctor-codex-skips-ai-memory-hook-s-codex-runs-a-hook-only-after-you-trust-it-and-a = ⚠ Codex { $value0 } ai-memory kancasını atlıyor: { $value1 }. Codex bir kancayı yalnızca siz ona güvendikten sonra ve komutu değiştiğinde yeniden çalıştırır. Codex'i açın, /hooks çalıştırın ve onlara güvenin; o zamana kadar Codex oturumları yakalanmaz.{ "\u000A" }
cli-doctor-project-coordinate-requested-current = { "  " }proje koordinatı: { $value0 } (istenen { $value1 }, geçerli { $value2 })
cli-doctor-collision-reason = { "    " }çakışma: { $value0 }
cli-doctor-project-coordinate-unavailable = { "  " }proje koordinatı: kullanılamıyor ({ $value0 })
cli-doctor-local-scope-marker = { "    " }yerel: kapsam { $value0 }, işaretçi { $value1 }
cli-doctor-repository-source-source-style = { "    " }depo: kaynak { $value0 }, stil { $value1 }
cli-doctor-canonical-candidate-canonical = { "    " }kurallı (canonical) aday: { $value0 }
cli-doctor-legacy-candidate-legacy = { "    " }eski (legacy) aday: { $value0 }
cli-doctor-marker-diagnostic-message = { "    " }işaretçi tanısı: { $value0 }
cli-export-okf-requesting-okf-bundle-from-server = sunucudan OKF paketi isteniyor
cli-finalize-session-no-open-sessions-matched = { $value1 }/{ $value2 } ile eşleşen açık { $value0 } oturumu yok
cli-finalize-session-finalized-session-s-for = { $value2 }/{ $value3 } için { $value0 } { $value1 } oturumu sonlandırıldı
cli-grant-no-grants = (yetki yok)
cli-grant-open-projects-admit-every-user-regardless-a-restricted-project-with-no-grant = Açık projeler her kullanıcıyı kabul eder; yetkisi (grant) olmayan kısıtlı bir proje ise yalnızca root'u kabul eder.
cli-grant-listing-grants = yetkiler listeleniyor
cli-grant-who-already-holds-on-project-nothing-changed = { $value0 } zaten { $value2 } üzerinde { $value1 } yetkisine sahip; hiçbir şey değiştirilmedi.
cli-grant-who-previous-on-project = { $value0 }: { $value3 } üzerinde { $value1 } -> { $value2 }.
cli-grant-who-now-holds-on-project = { $value0 } artık { $value2 } üzerinde { $value1 } yetkisine sahip.
cli-grant-no-longer-holds-anything-on-project = { $value0 } artık { $value1 } üzerinde hiçbir yetkiye sahip değil.
cli-grant-held-nothing-on-project-nothing-changed = { $value0 } { $value1 } üzerinde hiçbir yetkiye sahip değildi; hiçbir şey değiştirilmedi.
cli-grant-every-project-of-workspace = { $value0 } çalışma alanının her projesi
cli-install-instructions-would-write-into = # Şuraya yazılacaktı: { $value0 }{ "\u000A" }
cli-install-instructions-getting-cwd-for-install-instructions-target = install-instructions hedefi için CWD alınıyor
cli-install-instructions-note-neither-claude-md-nor-agents-md-exists-in-creating-claude-md-if-you-use = not: { $value0 } içinde ne CLAUDE.md ne de AGENTS.md var; CLAUDE.md oluşturuluyor. Codex / OpenCode / Cursor / Gemini CLI / Antigravity CLI / Kimi Code / Kiro CLI kullanıyorsanız `--target AGENTS.md` ile yeniden çalıştırın.
cli-install-mcp-ai-memory-this-install-s-hooks-sign-in-with-oidc-keeping-the-auth-token-key = [ai-memory] bu kurulumun kancaları OIDC ile oturum açar; eskisi gibi devam etmeleri için MCP girdisindeki --auth-token anahtarı korunuyor
cli-install-mcp-ai-memory-stored-the-bridge-s-key-in-the-mcp-entry-carries-no-token = [ai-memory] köprünün anahtarı { $value0 } içine kaydedildi; MCP girdisi token taşımıyor
cli-install-mcp-ai-memory-warning-already-holds-a-different-key-for-this-install-s-hooks-kee = [ai-memory] uyarı: { $value0 } bu kurulumun kancaları için zaten farklı bir anahtar tutuyor; eskisi gibi MCP girdisindeki --auth-token anahtarı korunuyor
cli-install-mcp-ai-memory-warning-could-not-store-the-key-under-e-keeping-it-in-the-mcp-entr = [ai-memory] uyarı: anahtar { $value0 } altına kaydedilemedi ({ $value1 }); eskisi gibi MCP girdisinde tutuluyor
cli-install-mcp-prime-agent-reads-the-token-from-prime-agent-token-env-export-it-where-you-l = { "  " }Prime Agent token'ı ${ $value0 } değişkeninden okur; prime-agent'ı başlattığınız yerde dışa aktarın (export).
cli-install-mcp-codex-reads-the-token-from-prime-agent-token-env-export-it-where-you-launch = { "  " }Codex token'ı ${ $value0 } değişkeninden okur; codex'i başlattığınız yerde dışa aktarın (export).
cli-install-mcp-entry-kept-disabled = { "  " }ai-memory uyarısı: { $path } '{ $name }' MCP sunucusunu kapalı tutuyor, bu nedenle siz orada yeniden açana kadar { $client } ai-memory'yi yüklemeyecektir.
cli-install-mcp-refusing-to-replace-user-owned-opencode-mcp-entry-in-the-selected-major-vers = seçilen ana-sürüm konumundaki kullanıcıya ait OpenCode MCP girdisi '{ $value0 }' değiştirilmesi reddediliyor
cli-install-mcp-refusing-to-replace-a-user-owned-opencode-mcp-entry-in-the-selected-major-ve = üretilen alternatif girdi taşınırken seçilen ana-sürüm konumundaki kullanıcıya ait OpenCode MCP girdisi '{ $value0 }' değiştirilmesi reddediliyor
cli-install-mcp-ai-memory-warning-preserving-ambiguous-opencode-mcp-entry-in-the-alternate-m = [ai-memory] uyarı: alternatif ana-sürüm konumundaki belirsiz OpenCode MCP girdisi '{ $value0 }' korunuyor
cli-install-mcp-mcp-is-present-but-not-an-object = `mcp` mevcut ancak bir nesne (object) değil
cli-install-mcp-a-user-owned-opencode-mcp-entry-occupies-the-selected-major-version-location = seçilen ana-sürüm konumunu kullanıcıya ait bir OpenCode MCP girdisi tutarken alternatif konumda üretilmiş bir girdi duruyor; her ikisi de korundu, çakışmayı çözdükten sonra açıkça --server-url ve --auth-token verin
cli-install-mcp-conflicting-generated-opencode-mcp-entries-exist-in-the-v1-and-v2-locations = V1 ve V2 konumlarında çakışan üretilmiş OpenCode MCP girdileri var; kurmadan önce açıkça --server-url ve --auth-token verin
cli-install-mcp-ai-memory-warning-preserving-user-owned-opencode-mcp-entry-in-the-selected-m = [ai-memory] uyarı: seçilen ana-sürüm konumundaki kullanıcıya ait OpenCode MCP girdisi korunuyor; ondan çıkarım yapmak yerine açıkça --server-url ve --auth-token verin
cli-install-mcp-internal-unsupported-json-mcp-client = dahili: desteklenmeyen JSON MCP istemcisi
cli-install-mcp-mcpservers-is-present-but-not-an-object = `mcpServers` mevcut ancak bir nesne (object) değil
cli-install-mcp-mcp-servers-is-present-but-not-an-object = `mcp.servers` mevcut ancak bir nesne (object) değil
cli-install-mcp-servers-is-present-but-not-an-object = `servers` mevcut ancak bir nesne (object) değil
cli-install-mcp-context-servers-is-present-but-not-an-object = `context_servers` mevcut ancak bir nesne (object) değil
cli-install-skills-ai-memory-note-skipped-the-grok-first-turn-rule-is-not-grok-home-hooks-ai-me = [ai-memory] not: Grok ilk-tur kuralı atlandı: { $value0 }, <grok home>/hooks/ai-memory.json olmadığı için bir Grok ana dizini adlandırmıyor
cli-install-skills-ai-memory-warning-skipped-grok-first-turn-handoff-rule-err = [ai-memory] uyarı: Grok ilk-tur devir kuralı atlandı: { $value0 }
cli-list-projects-table-header = { $value0 }  { $value1 }  { $value2 }  { $value3 }  SON GÜNCELLEME{ "\u000A" }
cli-llm-test-provider-is-required-unless-server-is-passed = --server geçilmediği sürece --provider gereklidir
cli-llm-test-model-is-required-unless-server-is-passed = --server geçilmediği sürece --model gereklidir
cli-llm-test-parsing-ai-memory-llm-headers-llm-headers = AI_MEMORY_LLM_HEADERS / llm_headers ayrıştırılıyor
cli-llm-test-building-llm-provider = LLM sağlayıcısı oluşturuluyor
cli-llm-test-prompt-is-required-unless-server-is-passed = --server geçilmediği sürece --prompt gereklidir
cli-llm-test-calling-provider-for-structured-output = yapılandırılmış çıktı için sağlayıcı çağrılıyor
cli-llm-test-calling-provider = sağlayıcı çağrılıyor
cli-message-popped-message-for-workspace-project = { $value1 }/{ $value2 } için { $value0 } iletisi alındı (pop).
cli-message-from-agent = { "  " }kimden: { $value0 }/{ $value1 } (ajan: { $value2 })
cli-message-sent-by = { "  " }gönderen: { $value0 }
cli-message-subject = { "  " }konu: { $value0 }
cli-message-nature = { "  " }nitelik: { $value0 }
cli-message-intent = { "  " }amaç: { $value0 }
cli-message-created = { "  " }oluşturulma: { $value0 }
cli-message-evidence = kanıt: { $value0 }
cli-mod-getting-cwd-for-project-auto-detect = proje otomatik algılaması için CWD alınıyor
cli-move-session-verb-session-from-to = { $value0 } { $value1 } oturumu, { $value2 } konumundan { $value3 } konumuna:
cli-move-session-session-row = { "  " }oturum satırı:           { $value0 }
cli-move-session-warning-warning = Uyarı: { $value0 }
cli-move-session-would-create-project-absent-created-on-confirm = { "  " }{ $value0 } projesi oluşturulacaktı (yok; --confirm ile oluşturulur)
cli-move-session-pre-move-checkpoint-oid = Taşıma öncesi kontrol noktası: { $value0 }
cli-move-session-checkpoint-oid = Kontrol noktası: { $value0 }
cli-move-session-verb-moved-of-total-session-s-from-to = { $value0 }: { $value2 } oturumdan { $value1 } tanesi { $value3 } konumundan { $value4 } konumuna:
cli-move-session-table-header = { $value0 } { $value1 } { $value2 } { $value3 } { $value4 } { $value5 } cwd
cli-move-session-note-rehomed-session-s-marked-re-home-already-had-their-session-row-in-the-d = Not: re-home olarak işaretlenen { $value0 } oturumun oturum satırı zaten hedefteydi; yalnızca dağınık satırları (yukarıdaki sayılar) toplandı.
cli-move-session-warning-warned-session-s-have-a-cwd-whose-basename-is-not-the-destination-pr = Uyarı: { $value0 } oturumun cwd taban adı (basename) hedef proje değil; bir .ai-memory.toml işaretçisi projeyi sabitlemedikçe bu dizinlerden başlayan yeni oturumlar hâlâ taban ada göre çözümlenir.
cli-move-session-gathering-observations-out-of-scopes-into-destination = { "  " }gözlemler { $value0 } kapsamdan { $value1 } içine toplanıyor:
cli-move-session-observation-s = { "    " }{ $value0 }/{ $value1 }: { $value2 } gözlem
cli-move-session-note-this-empties-every-scope-listed-above-not-only-the-one-named-as-the-sou = { "  " }Not: bu yalnızca kaynak olarak adlandırılanı değil, yukarıda listelenen her kapsamı boşaltır. Oturumu daha sonra geri taşımak tüm satırları tek bir projeye döndürür — burada gösterilen bölünme geri yüklenmez.
cli-move-session-observations = { "  " }gözlemler:               { $value0 }
cli-move-session-handoffs = { "  " }devirler:                { $value0 }
cli-move-session-consolidation-jobs = { "  " }pekiştirme işleri:       { $value0 }
cli-move-session-auto-improve-runs = { "  " }auto-improve çalıştırma: { $value0 }
cli-move-session-auto-improve-claims = { "  " }auto-improve talepleri:  { $value0 }
cli-move-session-page-page-version-s-moved-retired = { "  " }sayfa:                   { $value0 } ({ $value1 } sürüm taşındı, { $value2 } emekliye ayrıldı)
cli-profile-profile-on-share-deployment-server = Profil: açık ({ $value0 }; { $value1 } sunucusu)
cli-profile-profile-off-deployment-server = Profil: kapalı ({ $value0 } sunucusu)
cli-profile-enabled-share = { "  " }enabled = { $value0 }, share = { $value1 }
cli-profile-scope-entr-digest-of-bytes = { "  " }kapsam: { $value0 }/{ $value1 } — { $value2 } { $value3 ->
        [one] girdi
       *[other] girdi
    }, özet (digest) { $value4 } / { $value5 } bayt
cli-profile-scope-one-private-profile-per-user-pass-user-name-to-inspect-one = { "  " }kapsam: kullanıcı başına bir özel profil; birini incelemek için --user <name> geçin
cli-profile-scope-no-profile-entries-yet = { "  " }kapsam: henüz profil girdisi yok
cli-profile-digest-at-session-start-baseline-for-new-projects-bytes = { "  " }oturum başlangıcındaki özet: { $value0 } (yeni projeler için taban: { $value1 } bayt)
cli-profile-min-projects-apply-max-lines-llm = { "  " }min_projects = { $value0 }, apply_max_lines = { $value1 }, llm = { $value2 }
cli-profile-min-sessions-do-not-record = { "  " }min_sessions = { $value0 }, do_not_record = { $value1 }
cli-profile-every-project-contributes = { "  " }her proje katkıda bulunur
cli-profile-projects-that-opted-out-profile-contribute-false = { "  " }katkıdan çıkan projeler ([profile] contribute = false):
cli-profile-listing-the-profile = profil listeleniyor
cli-profile-no-profile-entries-yet = Henüz profil girdisi yok.
cli-profile-forgot-the-git-history-keeps-it = { $value0 } unutuldu (git geçmişi onu saklar).
cli-profile-was-not-in-the-profile-nothing-changed = { $value0 } profilde değildi; hiçbir şey değiştirilmedi.
cli-profile-reviewing-the-profile = profil gözden geçiriliyor
cli-profile-the-profile-is-off-on-this-server = Bu sunucuda profil kapalı.
cli-profile-profile-share-entr = Profil ({ $value0 }): { $value1 } { $value2 ->
        [one] girdi
       *[other] girdi
    }
cli-profile-next-pass-will-update = Sonraki geçiş güncelleyecek: { $value0 }
cli-profile-not-in-the-profile-yet-needs-more-projects-or-say-it-as-a-general-rule = Henüz profilde değil (daha fazla proje gerekiyor veya bunu genel bir kural olarak belirtin):
cli-profile-project-more-needed-people = { "  " }{ $value0 } ({ $value1 } { $value2 ->
        [one] proje
       *[other] proje
    }, { $value3 } tane daha gerekli{ $value4 })
cli-profile-edited-by-hand-left-alone = Elle düzenlendi, dokunulmadı: { $value0 }
cli-profile-forgotten-stays-out-until-you-say-it-again = Unutuldu, siz tekrar söyleyene kadar dışarıda kalır: { $value0 }
cli-profile-blocked-by-do-not-record = do_not_record tarafından kalıcı olarak engellendi: { $value0 }
cli-profile-fix-a-wrong-entry-ai-memory-profile-forget-path-reword-it-by-editing-the-pag = Yanlış bir girdiyi düzeltin: `ai-memory profile forget <path>`; sayfayı düzenleyerek yeniden ifade edin (bu durumda sizin olarak kalır).
cli-profile-rebuilding-the-profile = profil yeniden oluşturuluyor
cli-profile-rebuilt-the-profile-read-project-new-candidate-entr-written-unchanged = { $value0 } profili yeniden oluşturuldu: { $value1 } { $value2 ->
        [one] proje
       *[other] proje
    } okundu, { $value3 } yeni { $value4 ->
        [one] aday
       *[other] aday
    }, { $value5 } { $value6 ->
        [one] girdi
       *[other] girdi
    } yazıldı, { $value7 } değişmedi.
cli-profile-llm-calls-fell-back-to-the-zero-llm-path = { "  " }LLM çağrıları: { $value0 } ({ $value1 } tanesi sıfır-LLM yoluna düştü)
cli-profile-left-alone-edited-by-hand = { "  " }dokunulmadı (elle düzenlendi): { $value0 }
cli-profile-error-error = { "  " }hata: { $value0 }
cli-profile-reading-the-current-directory = geçerli dizin okunuyor
cli-profile-reading-the-profile-entries-for-this-project = bu proje için profil girdileri okunuyor
cli-profile-does-not-exist-nothing-to-remove = { $value0 } mevcut değil; kaldırılacak bir şey yok.
cli-profile-has-no-profile-block-nothing-to-remove = { $value0 } içinde profil bloğu yok; kaldırılacak bir şey yok.
cli-profile-removed-it-held-only-the-profile-block = { $value0 }: kaldırıldı (yalnızca profil bloğunu içeriyordu)
cli-profile-profile-block-removed = { $value0 }: profil bloğu kaldırıldı ({ $value1 })
cli-project-setting-project-access = proje erişimi ayarlanıyor
cli-project-repo-is-now-was = { $value0 } artık { $value1 } (önceden { $value2 } idi).
cli-project-repo-was-already-nothing-changed = { $value0 } zaten { $value1 } idi; hiçbir şey değiştirilmedi.
cli-project-these-users-have-written-to-repo-and-hold-no-grant-so-they-are-now-refused = Bu kullanıcılar { $value0 } içine yazdı ve hiçbir yetkiye sahip değil, bu nedenle artık reddediliyorlar:
cli-project-grant-the-ones-who-should-keep-access-ai-memory-user-grant-user-name-workspa = Erişimi koruması gerekenlere yetki verin: ai-memory user grant --user <name> --workspace { $value0 } --project { $value1 } --level write
cli-project-registry-canonicalizing-project-binding-checkout = proje bağlama çalışma kopyası kurallı hale (canonical) getiriliyor
cli-project-registry-locking-client-project-registry = istemci proje kayıt defteri kilitleniyor
cli-project-registry-serializing-client-project-registry = istemci proje kayıt defteri serileştiriliyor
cli-read-page-path = yol: { $value0 }{ "\u000A" }
cli-read-page-source = kaynak: { $value0 }{ "\u000A" }
cli-recent-page-s = { $value0 } sayfa:{ "\u000A" }
cli-recovery-acquiring-the-recovery-spool-lock = kurtarma kuyruğu (spool) kilidi alınıyor
cli-recovery-restoring-previously-quarantined-hook-events = önceden karantinaya alınmış kanca olayları geri yükleniyor
cli-recovery-quarantining-correlated-hook-events = ilişkilendirilmiş kanca olayları karantinaya alınıyor
cli-recovery-restoring-quarantined-hook-events = karantinaya alınmış kanca olayları geri yükleniyor
cli-recovery-ai-memory-server-at-is-unreachable-nothing-to-recover-yet = ai-memory: { $value0 } adresindeki sunucuya ulaşılamıyor — henüz kurtarılacak bir şey yok.
cli-recovery-journal-unreadable-error = { "  " }günlük: okunamıyor ({ $value0 })
cli-recovery-journal-entr-await-recovery-degraded-launch-es-failed-transcript-import-s = { "  " }günlük: { $value0 } { $value1 ->
        [one] girdi
       *[other] girdi
    } kurtarma { $value2 ->
        [one] { " bekliyor" }
       *[other] { " bekliyor" }
    } ({ $value3 } düşürülmüş başlatma, { $value4 } başarısız transkript içe aktarımı)
cli-recovery-spool-hook-event-s-queued-locally = { "  " }kuyruk: { $value0 } kanca olayı yerel olarak kuyrukta
cli-recovery-start-the-server-or-fix-ai-memory-server-url-then-run-ai-memory-recover-agai = Sunucuyu başlatın (veya AI_MEMORY_SERVER_URL değerini düzeltin), ardından `ai-memory recover` komutunu yeniden çalıştırın.
cli-recovery-ai-memory-recovering-against = ai-memory: { $value0 } karşısında kurtarılıyor…
cli-recovery-spool-another-drainer-held-the-lock-transcript-recovery-was-deferred = { "  " }kuyruk: kilidi başka bir boşaltıcı tutuyordu; transkript kurtarma ertelendi
cli-recovery-spool-hook-event-s-delivered-remain-queued-dropped = { "  " }kuyruk: { $value0 } kanca olayı teslim edildi, { $value1 } kuyrukta kaldı, { $value2 } düşürüldü
cli-recovery-recovery-is-incomplete-because-hook-events-remain-queued-or-were-dropped-exa = { "  " }kanca olayları kuyrukta kaldığı veya düşürüldüğü için kurtarma eksik kaldı; tam olarak ilişkilendirilmiş transkriptler karantinadaki olayların yerini hâlâ alabilir
cli-recovery-in = { "  " }[{ $value0 }] { $value1 } { $value2 }, { $value3 }/{ $value4 } içinde — { $value5 }
cli-recovery-events = { " " }({ $value0 } olay)
cli-recovery-recovered-event-s-across-journal-entr-failed-remain = { $value1 } günlük { $value2 ->
        [one] girdisi
       *[other] girdisi
    } genelinde { $value0 } olay kurtarıldı; { $value3 } başarısız; { $value4 } kaldı
cli-recovery-recovery-journal-error-error = kurtarma günlüğü hatası: { $value0 }
cli-recovery-failed-entries-stay-journaled-with-their-reason-fix-the-cause-and-re-run-ai = başarısız girdiler nedenleriyle birlikte günlükte kalır; nedeni düzeltip `ai-memory recover` komutunu yeniden çalıştırın (yeniden çalıştırmak güvenlidir — içe aktarmalar tekilleştirilir)
cli-reindex-opening-store-for-reindex = yeniden indeksleme için depo açılıyor
cli-reindex-checking-whether-the-sqlite-store-is-clean-for-reindex = SQLite deposunun yeniden indeksleme için temiz olup olmadığı denetleniyor
cli-reindex-opening-wiki = wiki açılıyor
cli-reindex-rebuilding-index-from-wiki = indeks wiki/ konumundan yeniden oluşturuluyor
cli-rename-project-one-of-from-or-project-id-is-required = --from veya --project-id seçeneklerinden biri gereklidir
cli-rename-workstream-getting-managed-workstream-checkout = yönetilen iş akışı çalışma kopyası alınıyor
cli-rename-workstream-workstream-already-has-that-name = '{ $value0 }' iş akışı zaten bu ada sahip.{ "\u000A" }
cli-rename-workstream-renamed-workstream-to-id = '{ $value0 }' iş akışı '{ $value1 }' olarak yeniden adlandırıldı.{ "\u000A" }    id: { $value2 }{ "\u000A" }
cli-repair-backfill-timestamps-note-returned-the-maximum-scanned-sessions-for-this-checkout-older-sessions = { "  " }not: { $value0 } bu çalışma kopyası için taranan azami oturum sayısını döndürdü; daha eski oturumlar mevcut olabilir ve dikkate alınmamıştır.
cli-restore-agents-backup-archive-not-found-at = { $value0 } konumunda yedek arşivi bulunamadı
cli-restore-agents-creating-restore-staging-directory = geri yükleme hazırlık dizini oluşturuluyor
cli-restore-agents-parsing-agent-backup-manifest = ajan yedek bildirimi ayrıştırılıyor
cli-restore-agents-archive-manifest-schema-version-is-not-supported-supported-1 = arşiv bildirim şeması sürümü { $value0 } desteklenmiyor (desteklenen: 1..={ $value1 })
cli-restore-agents-archive-manifest-contains-duplicate-asset-path = arşiv bildirimi yinelenen varlık yolu içeriyor: { $value0 }
cli-restore-agents-archive-manifest-references-missing-asset = arşiv bildirimi eksik bir varlığa atıfta bulunuyor: { $value0 }
cli-restore-agents-archive-asset-is-missing-its-required-sha-256-checksum = { $value0 } arşiv varlığının gerekli SHA-256 sağlama toplamı eksik
cli-restore-agents-sha-256-integrity-mismatch-for-asset-expected-got = { $value0 } varlığı için SHA-256 bütünlük uyuşmazlığı: beklenen { $value1 }, alınan { $value2 }
cli-restore-agents-archive-asset-has-unsafe-permission-bits-o = { $value0 } arşiv varlığında güvenli olmayan izin bitleri var: { $value1 }
cli-restore-agents-archive-manifest-maps-more-than-one-asset-to = arşiv bildirimi birden fazla varlığı { $value0 } konumuna eşliyor
cli-restore-agents-refusing-to-replace-non-file-destination = dosya olmayan { $value0 } hedefinin değiştirilmesi reddediliyor
cli-restore-agents-archive-contains-unmanifested-asset = arşiv bildirimde yer almayan { $value0 } varlığını içeriyor
cli-restore-agents-all-identical-count-selected-assets-are-already-identical-on-host-nothing-to = Seçilen { $value0 } varlığın tamamı ana bilgisayarda zaten birebir aynı. Geri yüklenecek bir şey yok.
cli-restore-agents-no-archive-assets-matched-the-selected-agent-and-scope-filters = Seçilen ajan ve kapsam filtreleriyle eşleşen arşiv varlığı yok.
cli-restore-agents-restoration-complete-created-updated-identical-skipped-existing = { "\u000A" }Geri yükleme tamamlandı: { $value0 } oluşturuldu, { $value1 } güncellendi, { $value2 } birebir aynı, { $value3 } atlandı (mevcut).
cli-restore-agents-note-this-archive-contains-sanitized-configurations-restored-mcp-configs-may = Not: bu arşiv temizlenmiş (sanitized) yapılandırmalar içerir. Geri yüklenen MCP yapılandırmaları '[REDACTED:...]' değerlerinin geçerli kimlik bilgileriyle değiştirilmesini gerektirebilir.
cli-restore-agents-skip-already-exists-pass-force-to-overwrite = { "  " }[SKIP] { $value0 } (zaten mevcut, üzerine yazmak için --force geçin)
cli-restore-agents-updated = { "  " }güncellendi: { $value0 }
cli-restore-agents-created = { "  " }oluşturuldu: { $value0 }
cli-restore-agents-restore-preview-dry-run-pass-apply-to-execute = Geri yükleme önizlemesi (dry-run, yürütmek için --apply geçin):{ "\u000A" }
cli-restore-agents-asset-row = { "  " }{ $value0 } [{ $value1 }] { $value2 } ({ $value3 } bayt) -> { $value4 }
cli-restore-agents-skipped-identical-count-identical-files = { "\u000A" }  ({ $value0 } birebir aynı dosya atlandı)
cli-restore-agents-note-archive-contains-sanitized-configurations-with-redacted-credentials = { "\u000A" }  Not: arşiv sansürlenmiş kimlik bilgilerine sahip temizlenmiş yapılandırmalar içerir.
cli-restore-agents-review-the-archive-source-and-listed-destinations-skills-plugins-and-instruc = { "\u000A" }Arşiv kaynağını ve listelenen hedefleri gözden geçirin: beceriler, eklentiler ve yönergeler etkin içeriklerdir. Geri yüklemek için `--apply` ile yeniden çalıştırın.
cli-restore-page-restoring-page-via-server = sayfa sunucu üzerinden geri yükleniyor
cli-resume-reading-the-current-checkout = geçerli çalışma kopyası okunuyor
cli-search-no-results-for-query = { $value0 } için sonuç yok{ "\u000A" }
cli-search-result-s-for-query = { $value1 } için { $value0 } sonuç:{ "\u000A" }
cli-search-scoped-hit = { "  " }{ $value0 }/{ $value1 }  { $value2 }  rank={ $value3 }
cli-search-hit = { "  " }{ $value0 }  rank={ $value1 }
cli-service-host-locating-the-running-ai-memory-binary = çalışan ai-memory ikili dosyası bulunuyor
cli-service-host-the-service-host-supervisor-stopped-unexpectedly = service-host denetleyicisi beklenmedik şekilde durdu
cli-setup-locating-your-home-directory = ev dizininiz bulunuyor
cli-setup-create-the-data-dir-and-write-with-a-new-root-bearer-token-in-auth-tokens-de = { "  " }- { $value0 } veri dizinini oluştur ve { $value1 } dosyasını yaz (veri dizini yeniyse auth-tokens/default içinde yeni bir kök bearer token ile)
cli-setup-keep-the-existing-install-at = { "  " }- { $value0 } konumundaki mevcut kurulumu koru ({ $value1 })
cli-setup-install-and-start-a-at = { "  " }- { $value1 } konumunda bir { $value0 } kur ve başlat{ $value2 }
cli-setup-service-reason-2 = { "  " }- servis: { $value0 }
cli-setup-model-download = Sunucu bir sonraki başlatılışında yerel gömme (embedding) modeli { $value0 }'ı (yaklaşık { $value1 } MB) { $value2 } adresinden { $value3 } konumuna indirir. İstek hiçbir verinizi göndermez; Hugging Face IP adresinizi ve zamanı görür. Bunu kapatmak için sunucu başlamadan önce { $value4 } içinde `embedding_provider = "none"` ayarlayın.
cli-setup-model-download-no-config = Bu dosya henüz mevcut değil: oluşturmak için `ai-memory init` çalıştırın, düzenleyin, ardından `ai-memory setup` çalıştırın.
cli-setup-wire-no-agent-none-name-one-with-agent-name = { "  " }- ajan bağlama: hiçbiri ({ $value0 }); --agent <name> ile birini adlandırın
cli-setup-wire-these-agents = { "  " }- şu ajanları bağla:
cli-setup-number-name-leave-it-to-its-enabled-ai-memory-plugin-which-carries-the-hooks = { "      " }{ $value0 }. { $value1 }: kancaları, MCP girdisini ve becerileri taşıyan etkinleştirilmiş ai-memory eklentisine ({ $value2 }) bırak
cli-setup-number-name-mcp-skills-why = { "      " }{ $value0 }. { $value1 }: { $value2 } + beceriler ({ $value3 })
cli-setup-check-healthz-memory-status-and-doctor-read-only = { "  " }- /healthz, memory_status ve doctor denetimlerini yap (salt okunur)
cli-setup-also-supported-not-in-this-plan-add-with-agent-name = Ayrıca desteklenenler, bu planda yok (--agent <name> ile ekleyin): { $value0 }
cli-setup-nothing-was-changed-there-is-no-terminal-to-confirm-this-plan-on-re-run-ai-m = hiçbir şey değiştirilmedi: bu planı onaylayacak bir terminal yok. Uygulamak için `ai-memory setup --yes` komutunu yeniden çalıştırın.
cli-setup-proceed-y-n-or-type-the-numbers-of-the-agents-to-wire-e-g-1-3 = Devam edilsin mi? [y/N], veya bağlanacak ajanların numaralarını yazın (örn. 1 3):{ " " }
cli-setup-proceed-y-n = Devam edilsin mi? [y/N]{ " " }
cli-setup-reading-the-answer = yanıt okunuyor
cli-setup-calling-memory-status = memory_status çağrılıyor
cli-setup-web-binding-the-setup-page-to-127-0-0-1 = kurulum sayfası 127.0.0.1'e bağlanıyor
cli-setup-web-open-the-setup-page-to-choose-your-agents-and-apply-url = Ajanlarınızı seçmek ve uygulamak için kurulum sayfasını açın:{ "\u000A" }{ "\u000A" }  { $value0 }{ "\u000A" }
cli-setup-web-it-answers-only-on-this-machine-over-ssh-forward-the-port-first-ssh-l-port-1 = Yalnızca bu makinede yanıt verir. SSH üzerinden önce portu yönlendirin (`ssh -L { $value0 }:127.0.0.1:{ $value1 } <host>`) ve aynı adresi açın. Hiçbir şey değiştirmeden durdurmak için burada Ctrl-C'ye basın.
cli-setup-web-the-setup-page-was-idle-for-15-minutes-stopping-it = Kurulum sayfası 15 dakika boşta kaldı; durduruluyor.
cli-setup-web-serving-the-setup-page = kurulum sayfası sunuluyor
cli-setup-web-the-setup-page-closed-nothing-was-changed = Kurulum sayfası kapandı; hiçbir şey değiştirilmedi.
cli-setup-web-setup-finished-with-problems-see-the-output-on-the-page-or-run-ai-memory-set = kurulum sorunlarla tamamlandı; sayfadaki çıktıya bakın veya burada `ai-memory setup` çalıştırın
cli-setup-web-the-setup-page-stopped-while-setup-was-still-running = kurulum hâlâ çalışırken kurulum sayfası durdu
cli-show-canonicalizing-the-current-directory = geçerli dizin kurallı hale (canonical) getiriliyor
cli-show-invalid-project-name-name-use-lowercase-ascii-letters-digits-dot-dash-or-und = geçersiz proje adı { $value0 }: bir harf veya rakamla başlayan küçük ASCII harfleri, rakamlar, nokta, tire veya alt çizgi kullanın
cli-show-project-directory-already-exists = proje dizini zaten mevcut: { $value0 }
cli-show-writing-the-staged-project-marker = hazırlanmış proje işaretçisi yazılıyor
cli-show-project-directory-appeared-while-it-was-being-prepared = hazırlanırken proje dizini ortaya çıktı: { $value0 }
cli-show-created = oluşturuldu: { $value0 }
cli-status-local-spool-server-unreachable-rendered = yerel kuyruk (sunucuya ulaşılamıyor): { $value0 }
cli-status-local-spool-server-unreachable = yerel kuyruk (sunucuya ulaşılamıyor):
cli-status-local-spool-rendered = yerel kuyruk: { $value0 }
cli-status-local-spool = yerel kuyruk:
cli-status-pending = { "  " }bekleyen:   { $value0 }
cli-status-oldest = { "  " }en eski:    { $value0 }
cli-status-retries = { "  " }yeniden deneme: { $value0 }
cli-status-the-spool-is-full-events-newly-captured-events-are-dropped-until-space-is-av = { "  " }Kuyruk dolu ({ $value0 } olay): yer açılana kadar yeni yakalanan olaylar düşürülüyor. Kaybı durdurmak için sunucuyu geri getirin.
cli-status-the-spool-is-full-events-newly-captured-events-are-dropped-until-space-is-av-reachable = { "  " }Kuyruk dolu ({ $value0 } olay): yer açılana kadar yeni yakalanan olaylar düşürülüyor.
cli-status-event-s-are-queued-locally-and-will-be-delivered-once-the-server-is-reachabl = { "  " }{ $value0 } olay yerel olarak kuyrukta ve sunucuya tekrar ulaşıldığında teslim edilecek.
cli-status-event-s-are-queued-locally = { "  " }{ $value0 } olay yerel olarak kuyrukta.
cli-status-windows-logon-server-unreachable-rendered = windows oturum açma (sunucuya ulaşılamıyor): { $value0 }
cli-status-windows-logon-rendered = windows oturum açma: { $value0 }
cli-status-server-reachable-unauthenticated = sunucuya { $url } adresinden ulaşılabiliyor, ancak bu istek kimlik doğrulaması yapılmamıştı (status AI_MEMORY_AUTH_TOKEN, [auth].bearer_token_file veya ai-memory login'i denetler; hook --auth-token kullanılmaz)
cli-status-server-reachable-forbidden = sunucuya { $url } adresinden ulaşılabiliyor, ancak status çok-kullanıcılı bir sunucuda root/admin izinleri gerektirir
cli-status-server-reachable-error = sunucuya { $url } adresinden ulaşılabiliyor, { $status } durum kodunu döndürdü
cli-status-server-reachable-unprocessed = sunucuya { $url } adresinden ulaşılabiliyor, ancak yanıt işlenemedi
cli-uninstall-warning-skipping-the-active-omp-profile-error = uyarı: etkin OMP profili atlanıyor: { $value0 }
cli-uninstall-warning-skipping-symlinked-claude-settings = uyarı: sembolik bağlantılı Claude Code ayarları atlanıyor: { $value0 }
cli-uninstall-getting-cwd-for-hook-removal = kanca kaldırma için CWD alınıyor
cli-uninstall-getting-cwd-for-instruction-removal = yönerge kaldırma için CWD alınıyor
cli-uninstall-getting-cwd-for-skill-removal = beceri kaldırma için CWD alınıyor
cli-uninstall-nothing-to-remove-ai-memory-wiring-not-found = Kaldırılacak bir şey yok. ai-memory bağlantısı bulunamadı.
cli-uninstall-would-remove-from = { $value1 } içinden { $value0 } kaldırılacaktı
cli-uninstall-would-delete = { $value0 } silinecekti ({ $value1 })
cli-uninstall-skipped-because-it-no-longer-looks-like-an-ai-memory-generated = artık ai-memory tarafından üretilmiş bir { $value1 } gibi görünmediği için { $value0 } atlandı
cli-uninstall-deleted = ✓ { $value0 } silindi
cli-uninstall-removed-empty-directory = ✓ boş dizin { $value0 } kaldırıldı
cli-uninstall-stopped-and-removed-the-user-service = ✓ kullanıcı servisi { $value0 } durduruldu ve kaldırıldı
cli-uninstall-would-stop-and-remove-the-user-service = kullanıcı servisi { $value0 } durdurulup kaldırılacaktı
cli-uninstall-leaving-ai-memory-setup-did-not-write-it-or-it-was-edited-since-remove-it-yo = { $value0 } bırakılıyor: `ai-memory setup` bunu yazmadı veya o zamandan beri düzenlendi; ai-memory çalıştırıyorsa kendiniz kaldırın
cli-uninstall-wiring-removed-ai-memory-s-server-data-live-in-its-container-volume = Bağlantı kaldırıldı. ai-memory sunucusu + verileri kendi kapsayıcısında/biriminde yaşar —
cli-uninstall-tear-those-down-manually = bunları elle kaldırın:
cli-uninstall-docker-compose-f-docker-docker-compose-yml-down-v = { "  " }docker compose -f docker/docker-compose.yml down -v
cli-uninstall-docker-volume-rm-ai-memory-data-if-you-used-the-default-volume = { "  " }docker volume rm ai-memory-data   # varsayılan birimi kullandıysanız
cli-uninstall-rm-f-bin-ai-memory-the-wrapper-script-if-installed = { "  " }rm -f bin/ai-memory               # kuruluysa sarmalayıcı betik
cli-uninstall-local-data-dir-was-left-intact-to-wipe-it-ai-memory-reset-confirm-or-re-run = Yerel veri dizini olduğu gibi bırakıldı. Sıfırlamak için: `ai-memory reset --confirm` (veya --purge-data ile yeniden çalıştırın).
cli-upgrade-already-up-to-date-current = zaten güncel ({ $value0 })
cli-upgrade-no-github-release-asset-for-this-os-arch = bu OS/mimari için GitHub sürüm varlığı yok
cli-upgrade-creating-extract-temp-dir = geçici çıkarma dizini oluşturuluyor
cli-upgrade-extracting-release-archive = sürüm arşivi çıkarılıyor
cli-upgrade-downloading-asset-tag = → { $value0 } indiriliyor ({ $value1 })
cli-upgrade-release-archive-checksum-mismatch-expected-expected-got-actual = sürüm arşivi sağlama toplamı uyuşmazlığı (beklenen { $value0 }, alınan { $value1 })
cli-upgrade-checksum-ok = { "  " }✓ sağlama toplamı tamam
cli-upgrade-executable-has-no-parent-directory = çalıştırılabilir dosyanın üst dizini yok
cli-upgrade-replacing = → değiştiriliyor: { $value0 }
cli-upgrade-refreshing = → yenileniyor: { $value0 }
cli-upgrade-skipping-unknown-staged-agent-dir-name = { "  " }(bilinmeyen hazırlanmış ajan dizini `{ $value0 }` atlanıyor)
cli-user-creating-human-user = insan kullanıcı oluşturuluyor
cli-user-listing-users = kullanıcılar listeleniyor
cli-user-no-registered-users = (kayıtlı kullanıcı yok)
cli-user-resetting-password = parola sıfırlanıyor
cli-user-disabling-user = kullanıcı devre dışı bırakılıyor
cli-user-disabled-user = ✓ '{ $value0 }' kullanıcısı devre dışı bırakıldı
cli-user-enabling-user = kullanıcı etkinleştiriliyor
cli-user-enabled-user = ✓ '{ $value0 }' kullanıcısı etkinleştirildi
cli-user-patching-user = kullanıcı güncelleniyor
cli-user-updated-user = ✓ '{ $value0 }' kullanıcısı güncellendi ({ $value1 })
cli-user-verb-user = ✓ { $value0 } kullanıcı '{ $value1 }'
cli-user-name-name = { "  " }ad:    { $value0 }
cli-user-email-email = { "  " }e-posta: { $value0 }
cli-user-role-store-this-temporary-password-now-it-will-not-be-shown-again-the-user-m = { "  " }rol:   { $value0 }{ "\u000A" }{ "\u000A" }Bu geçici parolayı şimdi saklayın — bir daha GÖSTERİLMEYECEKTİR. Kullanıcı bir sonraki oturum açışında parolayı değiştirmelidir.
cli-workstreams-inspecting-managed-workstream-checkout = yönetilen iş akışı çalışma kopyası inceleniyor
cli-workstreams-workstream-pagination-offset-overflow = iş akışı sayfalama başlangıç konumu (offset) taşması
cli-workstreams-managed-workstreams-for-workspace-project = { $value0 }/{ $value1 } için yönetilen iş akışları:{ "\u000A" }
cli-write-page-reading-body-from-stdin = gövde stdin'den okunuyor
cli-write-page-writing-page-via-server = sayfa sunucu üzerinden yazılıyor
cli-install-hooks-internal-the-muse-settings-path-is-resolved-before-apply = dahili: Muse ayar yolu apply öncesinde çözümlenir
cli-install-hooks-could-not-resolve-current-dir-for-grok-project-configuration = Grok proje yapılandırması için geçerli dizin çözümlenemedi
cli-install-hooks-grok-project-configuration-may-override-grok-home-pass-explicit-server-url-a = { $value0 } Grok proje yapılandırması GROK_HOME değerini geçersiz kılabilir; MCP ayarlarını çıkarsamak yerine açıkça --server-url ve --auth-token verin
cli-presentation-doctor-capture-coverage = DOCTOR / yakalama kapsamı
cli-presentation-connection = Bağlantı
cli-presentation-capture-coverage-for-server = { $value0 }/{ $value1 } için yakalama kapsamı (sunucu { $value2 })
cli-presentation-identity-server = { "  " }kimlik: { $value0 } ({ $value1 }, sunucu { $value2 })
cli-presentation-identity-unavailable = { "  " }kimlik: kullanılamıyor
cli-presentation-auth = { "  " }auth: { $value0 }
cli-presentation-ai-memory-capture-owner-is-active-native-capture-is-suppressed-in-this-proce = { "  " }AI_MEMORY_CAPTURE_OWNER etkin: bu süreçte doğal (native) yakalama bastırıldı.{ "\u000A" }  Harici üreticinin olayları teslim ettiğini doğrulayın.
cli-presentation-capture-coverage-unavailable = { "  " }yakalama kapsamı: kullanılamıyor ({ $value0 })
cli-presentation-capture-health = Yakalama sağlığı
cli-presentation-recent-window-all-on-disk-sessions = { "  " }son pencere: diskteki tüm oturumlar{ "\u000A" }
cli-presentation-recent-window-last-days = { "  " }son pencere: son { $value0 } gün{ "\u000A" }
cli-presentation-the-settings-marker-has-an-invalid-capture-section-it-fails-closed-file-and = ⚠ { $value0 }: ayar işaretçisi geçersiz bir `[capture]` bölümüne sahip.{ "\u000A" }  Güvenli şekilde kapalı kalır (fail-closed) — orada dosya ve kabuk aracı içeriği üstveriye indirgenir, hiçbir şey sızmaz — ancak geçersiz kaldığı sürece `ignore_paths` hariç tutmaları UYGULANMAZ. TOML'u düzeltin ve doğrulamak için `ai-memory doctor` komutunu yeniden çalıştırın.{ "\u000A" }
cli-presentation-note-a-shell-powershell-hook-install-does-not-enforce-capture-policy-v1-excl = Not: kabuk/PowerShell kanca kurulumu capture-policy v1'i zorlamaz — aşağıdaki "excluded" yalnızca doğal (native) bir kanca kurulumunda veya üretilmiş bir entegrasyonda geçerlidir. Yapılandırılmış kanca komutunu kontrol edin; bir dry-run `ai-memory install-hooks` komutu etkin olanı değil seçilen kurulum yolunu raporlar.{ "\u000A" }
cli-presentation-no-local-harness-sessions-found-for-this-project-server-capture-counts-are-u = { "  " }Bu proje için yerel araç (harness) oturumu bulunamadı; sunucu yakalama sayıları kullanılamıyor.
cli-presentation-no-local-harness-sessions-found-for-this-project-and-nothing-captured-yet = { "  " }Bu proje için yerel araç (harness) oturumu bulunamadı ve henüz hiçbir şey yakalanmadı.
cli-presentation-agent-coverage = Ajan kapsamı
cli-presentation-agent-row = { "  " }{ $value0 } { $value1 } { $value2 } yerel ({ $value3 } yakın) → { $value4 } yakalandı
cli-presentation-no-captured-session-check-the-external-producer-and-repository-policy = { "      " }Yakalanmış oturum yok: harici üreticiyi ve depo ilkesini kontrol edin.
cli-presentation-ran-here-but-nothing-was-captured-install-its-hook-ai-memory-install-hooks-a = { "      " }└ burada çalıştı ancak hiçbir şey yakalanmadı — kancasını kurun:{ "\u000A" }        ai-memory install-hooks --agent { $value0 } --apply
cli-presentation-claude-code-uncaptured-may-be-an-sdk-or-acp-host-without-user-setting-sources = { "      " }  bir SDK/ACP ana bilgisayarı (--setting-sources `user` olmadan veya CLAUDE_AGENT_SDK_*) tarafından başlatıldıysa, kullanıcı düzeyindeki kancalar ve eklentiler yüklenmez; başlatma klasörüne kurun:{ "\u000A" }        ai-memory install-hooks --agent claude-code --apply --config-file <launch-dir>/.claude/settings.local.json
cli-presentation-count-session-s-contain-events-from-multiple-capture-sources-backfill-can-al = { "      " }{ $value0 } oturum birden fazla yakalama kaynağından olaylar içeriyor.{ "\u000A" }      Geriye dönük aktarım da kaynak üstverisini karıştırabilir; bu yinelenen yakalamayı kanıtlamaz.
cli-presentation-native-memory-file = { "      " }yerel bellek: { $value0 } ({ $value1 } { $value2 ->
        [one] dosya
       *[other] dosya
    })
cli-presentation-capture = { "      " }yakalama: { $value0 }
cli-presentation-capture-verdict-unavailable-server-capture-counts-could-not-be-resolved = { "\u000A" }Yakalama kararı kullanılamıyor: sunucu yakalama sayıları çözümlenemedi.
cli-presentation-every-harness-that-ran-in-this-project-recently-is-captured-on-the-server = { "\u000A" }✓ Yakın zamanda bu projede çalışan her araç (harness) sunucuda yakalanıyor.
cli-presentation-harness-es-ran-here-recently-with-no-captured-sessions-remedy = { "\u000A" }⚠ Yakın zamanda burada çalışan { $value0 } araçta yakalanmış oturum yok: { $value1 }.{ "\u000A" }  { $value2 }
cli-presentation-status-memory-capture = STATUS / bellek ve yakalama
cli-presentation-server = { "  " }sunucu:       { $value0 }
cli-presentation-data-dir = { "  " }data-dir:     { $value0 }
cli-presentation-db = { "  " }db:           { $value0 }
cli-presentation-bind = { "  " }bind:         { $value0 }
cli-presentation-auth-2 = { "  " }auth:         { $value0 }
cli-presentation-memory = Bellek
cli-presentation-pages-all-versions = { "  " }sayfalar:     { $value0 } (tüm sürümler: { $value1 })
cli-presentation-sessions = { "  " }oturumlar:    { $value0 }
cli-presentation-observations = { "  " }gözlemler:    { $value0 }
cli-presentation-search-index = Arama indeksi
cli-presentation-fts-pages-observations = { "  " }fts:          sayfalar { $value0 }/{ $value1 }; gözlemler { $value2 }/{ $value3 }
cli-presentation-embeddings-rows-latest-pages-missing = { "  " }gömmeler:     { $value0 } satır; { $value1 } en son sayfa eksik
cli-presentation-unembeddable-empty-body-no-embedder-can-cover-these = { "    " }gömülemez: { $value0 } (boş gövde; hiçbir gömücü bunları kapsayamaz)
cli-presentation-dim-rows = { "    " }{ $value0 }/{ $value1 } dim { $value2 }: { $value3 } satır
cli-presentation-embed-failures-unresolved-recovered-since = { "    " }gömme hataları: { $value0 } çözülmemiş (o zamandan beri { $value1 } kurtarıldı)
cli-presentation-storage-links = Depolama ve bağlantılar
cli-presentation-storage-on-disk-reclaimable-pct-1 = { "  " }depolama:     diskte { $value0 }, { $value1 } geri kazanılabilir (%{ $value2 })
cli-presentation-filesystem-free = { "    " }dosya sisteminde boş: { $value0 }
cli-presentation-would-return-it-blocks-writes-while-it-runs = { "    " }`{ $value0 }` bunu geri döndürür (çalışırken yazmaları engeller)
cli-presentation-links-latest-page-links-unresolved-stale = { "  " }bağlantılar:  { $value0 } en son sayfa bağlantısı (çözülmemiş: { $value1 }, eski: { $value2 })
cli-presentation-typed-edges = { "    " }türlü kenarlar: { $value0 }
cli-presentation-wiki-format-migrated-pre-migration-backup-still-on-disk-path = { "  " }wiki biçimi:  { $value0 }; geçiş öncesi yedek hâlâ diskte: { $value1 } ({ $value2 })
cli-presentation-wiki-format-migrated = { "  " }wiki biçimi:  { $value0 }
cli-presentation-capture-delivery = Yakalama ve teslimat
cli-presentation-write-queue-queued-capacity = { "  " }yazma kuyruğu: { $value0 }/{ $value1 }
cli-presentation-spool = { "  " }kuyruk (spool):
cli-presentation-pending = { "    " }bekleyen:   { $value0 }
cli-presentation-oldest = { "    " }en eski:    { $value0 }
cli-presentation-retries = { "    " }yeniden deneme: { $value0 }
cli-presentation-recovery = { "  " }kurtarma:
cli-presentation-journal-journal-pending-pending-journal-degraded-degraded-journal-finish-fai = { "    " }günlük:     { $value0 } bekleyen ({ $value1 } düşürülmüş, { $value2 } bitirme-başarısız)
cli-presentation-error-error = { "    " }hata:       { $value0 }
cli-presentation-action-run = { "    " }eylem:      `{ $value0 }` çalıştırın
cli-presentation-ingest-server-this-process = { "  " }alım (sunucu, bu süreç):
cli-presentation-accepted = { "    " }kabul edilen: { $value0 }
cli-presentation-dropped-capture-policy = { "    " }düşürülen:  { $value0 } (yakalama ilkesi)
cli-presentation-outcomes-stored-replayed-resumed-ignored-end-failed = { "    " }sonuçlar:   { $value0 } saklandı, { $value1 } yeniden oynatıldı, { $value2 } sürdürüldü, { $value3 } son yoksayıldı, { $value4 } başarısız
cli-presentation-drops-unauthorized-collision-invalid = { "    " }düşmeler:   { $value0 } yetkisiz, { $value1 } çakışma, { $value2 } geçersiz
cli-presentation-shed-saturated-rate-limited = { "    " }atılan:     { $value0 } doygun, { $value1 } hız-sınırlı
cli-presentation-last-write = { "    " }son yazma:  { $value0 }
cli-presentation-capture-mode-allowlist-repositories-without-a-ai-memory-toml-marker-send-not = { "  " }yakalama modu: allowlist — .ai-memory.toml işaretçisi olmayan depolar hiçbir şey göndermez
cli-presentation-optional-models = İsteğe bağlı modeller
cli-presentation-providers = { "  " }sağlayıcılar:
cli-presentation-llm = { "    " }llm:       { $value0 }
cli-presentation-llm-default = { "    " }llm (varsayılan): { $value0 }
cli-presentation-llm-task = { "    " }llm ({ $value0 }): { $value1 } · { $value2 }
cli-presentation-embedding = { "    " }embedding: { $value0 }
cli-presentation-retry-hint = { "    " }yeniden dene: { $value0 }
cli-presentation-fallback-chain = { "    " }yedek zinciri:
cli-doctor-an-authorized-write-can-promote-this-project-name-in-place = { "    " }yetkili bir yazma işlemi bu proje adını yerinde yükseltebilir{ "\u000A" }
cli-list-projects-no-projects-found = Proje bulunamadı.{ "\u000A" }
cli-read-page-expired-true = süresi dolmuş: true{ "\u000A" }
cli-recent-no-recent-pages = yakın tarihli sayfa yok{ "\u000A" }
cli-recovery-no-session-id = (oturum kimliği yok)
cli-setup-named-with-agent = --agent ile adlandırılmış
cli-workstreams-no-managed-workstreams-for-this-checkout = Bu çalışma kopyası için yönetilen iş akışı yok.{ "\u000A" }
cli-workstreams-no-linked-harnesses = bağlı araç yok
cli-presentation-unavailable = kullanılamıyor

cli-help-option-help = Yardımı yazdır
cli-help-option-version = Sürümü yazdır
cli-help-commands = Komutlar
cli-parse-unknown-argument = Bilinmeyen argüman
cli-parse-unknown-command = Bilinmeyen komut
cli-parse-missing-command = Bir komut gerekli
cli-parse-required-argument = Gerekli bir argüman eksik
cli-parse-conflicting-arguments = Argümanlar birleştirilemez
cli-parse-value-count = Yanlış değer sayısı
cli-parse-invalid-value = Geçersiz argüman değeri
cli-parse-help-hint = Daha fazla bilgi için 'ai-memory --help' çalıştırın.
cli-help-options = Seçenekler
cli-help-arguments = Argümanlar
cli-help-template = { "{before-help}{name} {version}\u000A{about-with-newline}\u000AKullanım: {usage}\u000A\u000A{all-args}{after-help}" }

cli-http-server-response = { $method } { $path }: sunucu { $status } döndürdü: { $detail }
cli-http-configured-server-hint = { "\u000A" }AI_MEMORY_SERVER_URL { $value0 } olarak ayarlanmış ancak hiçbir şey yanıt vermedi (reddedildi veya zaman aşımına uğradı). Sunucunun çalıştığını, portun bu ana bilgisayardan erişilebilir olduğunu ve (uzaktaysa) güvenlik duvarı + bearer-token yapılandırmasının eşleştiğini kontrol edin.
cli-http-default-server-hint = { "\u000A" }AI_MEMORY_SERVER_URL ayarlanmamış; CLI varsayılan olarak { $value0 } adresini kullandı ve hiçbir şey yanıt vermedi (reddedildi veya zaman aşımına uğradı). Sunucunuz başka bir makinede (örn. bir homelab) bulunuyorsa, yeniden çalıştırmadan önce `export AI_MEMORY_SERVER_URL=http://<server>:49374` ve (auth açıksa) `export AI_MEMORY_AUTH_TOKEN=<token>` yapın.
cli-http-unreachable = { $value0 } adresine ulaşılamadı.{ $value1 }
cli-http-request-failed = { $value0 } adresine HTTP isteği başarısız oldu

cli-status-client-version = ai-memory { $value0 } (istemci)
cli-status-major-version-mismatch = ⚠ İstemci { $value0 } ancak sunucu { $value1 }: ana sürüm farkı nedeniyle birbirlerinin isteklerini anlamayabilirler. Eski tarafı yükseltin.
cli-status-provider-disabled = devre dışı
cli-status-provider-unknown = { $value0 } bilinmiyor (henüz çağrı yok)
cli-status-time-unknown = bilinmeyen zaman
cli-status-provider-ok = { $value0 } tamam (son çağrı: { $value1 })
cli-status-provider-error = { $value0 } hata ({ $value1 })
cli-status-last-error = son hata: { $value0 }
cli-auth-posture-token = bearer token
cli-auth-posture-loopback = yok (loopback) — düzeltme: `{ $value0 }`
cli-auth-posture-none = yok — sunucuda AI_MEMORY_AUTH_TOKEN ayarlayın

cli-table-workspace = ÇALIŞMA ALANI
cli-table-project = PROJE
cli-table-project-id = PROJE KİMLİĞİ
cli-table-pages = SAYFALAR

## Etkileşimli seçimler ve kurulum tamamlanması.

cli-picker-project = Proje
cli-picker-new-project = + Yeni proje
cli-picker-new-project-detail = bir dizin oluştur ve ajan bağlamını kur
cli-picker-agent-title = Ajan | { $value0 }
cli-picker-resume-title = İş akışını sürdür
cli-picker-horizontal-hint = sol/sağ araç
cli-picker-empty = seçilecek bir şey yok
cli-picker-no-match = Eşleşen iş akışı yok — aramayı düzenleyin veya temizlemek için Esc'ye basın
cli-picker-search-title = { $title } [{ $matching }/{ $total }] | arama: { $query }
cli-picker-project-name = Yeni proje adı
cli-picker-name-required = bir ad yazın
cli-picker-name-policy = küçük harf, rakam, nokta, tire veya alt çizgi kullanın
cli-picker-name-exists = { $value0 } burada zaten mevcut
cli-picker-create-hint = { "  enter oluştur | esc iptal" }
cli-picker-search-hint = { "  aramak için yazın | ↑↓ taşı | ←→ araç | enter seç | esc temizle/iptal" }
cli-picker-paged-hint = { "  " }yukarı/aşağı taşı{ $horizontal } | pgup/pgdn sayfa | enter seç | esc iptal [{ $selected }/{ $total }]
cli-picker-basic-hint = { "  " }yukarı/aşağı taşı{ $value0 } | enter seç | esc iptal
cli-setup-ready-no-agent = ai-memory kuruldu, ancak hiçbir ajan bağlanmadı; `ai-memory setup --agent <name>` çalıştırın.
cli-setup-ready-one = ai-memory kuruldu. Yeni kancaları ve MCP girdisini yüklemesi için { $value0 } uygulamasını yeniden başlatın, ardından ona şunu sorun: "Bu proje hakkında ne hatırlıyorsun?" Yanıtını ai-memory araçları üzerinden verir; yeni bir kurulum henüz hiçbir şey hatırlamaz ve bundan sonraki her oturum yakalanır.
cli-setup-ready-many = ai-memory kuruldu. Yeni kancaları ve MCP girdisini yüklemeleri için { $value0 } uygulamalarını yeniden başlatın, ardından birine şunu sorun: "Bu proje hakkında ne hatırlıyorsun?" Yanıtını ai-memory araçları üzerinden verir; yeni bir kurulum henüz hiçbir şey hatırlamaz ve bundan sonraki her oturum yakalanır.
cli-setup-codex-trust = ai-memory kuruldu, ancak Codex { $count } ai-memory kancasını henüz onaylamadı: { $hooks }. Codex siz güvenene kadar bir kancayı atlar, bu nedenle o zamana kadar Codex oturumları yakalanmaz. Gerekli eylem: Codex'i açın, /hooks çalıştırın ve onlara güvenin. { $closing }
cli-setup-web-sign-in = web UI: { $value0 } (servis --enable-web ile çalışır); tarayıcı kullanıcı adı ve parola istediğinde herhangi bir kullanıcı adı ve parola olarak { $value1 } içeriğini kullanın
cli-api-key-confirm-rotate = '{ $value0 }' API anahtarı yenilensin mi (rotate)? Eski gizli anahtarı kullanan mevcut istemciler hemen 401 hatası alacaktır. (y/N) { " " }
cli-api-key-confirm-revoke = '{ $value0 }' API anahtarı iptal edilsin mi? (y/N) { " " }
cli-user-confirm-password = '{ $value0 }' kullanıcısının parolası sıfırlansın mı? Mevcut parolası hemen çalışmayı durdurur. (y/N) { " " }
cli-user-confirm-disable = '{ $value0 }' kullanıcısı için insan oturum açma devre dışı bırakılsın mı? (y/N) { " " }
cli-setup-ready-prefix = { "ai-memory kuruldu. " }
cli-config-load-failed = ai-memory yapılandırması yüklenemedi
cli-error-report = Hata: { $message }
cli-error-caused-by = Nedeni:
cli-run-project-split-explain = 🔀 Bu oturum { $workspace }/{ $old } içinde bulunuyor (depo bir uzak depoya sahip olmadan önce klasöre göre adlandırılmış); bu çalışma kopyası artık { $workspace }/{ $new } ve hâlâ boş. { $old } → { $new } olarak yeniden adlandırmak her oturumu ve sayfayı korur ve boş proje { $archive } olarak tutulur.
cli-run-project-split-prompt = Yeniden adlandırıp devam edilsin mi? [Y/n]{ " " }
cli-run-project-split-repaired = { $workspace }/{ $old } → { $workspace }/{ $new } olarak yeniden adlandırıldı; oturum yeniden başlatılıyor.
cli-repair-split-done = Birleştirildi: { $workspace }/{ $project } artık { $identity } kimliğine sahip; boş proje { $workspace }/{ $archived } olarak tutuluyor.
cli-reclaim-ledger-versions-breakdown = { $value0 } yerini almış sürüm; { $value1 } canlı baş (head).
cli-reclaim-ledger-versions-would-delete-total = { $value1 } günlük yolu genelinde { $value2 } sayfa gövdesi taşıyan { $value0 } günlük satırı silinecekti.
cli-reclaim-ledger-versions-deleted-total = { $value1 } günlük yolu genelinde { $value2 } sayfa gövdesi taşıyan { $value0 } günlük satırı silindi.

cli-http-launch-endpoint-hint = Yapılandırılan { $value0 } uç noktası ai-memory'nin beklenen sağlık yanıtını döndürmedi. Bu adresi başka bir servis kullanıyor olabilir veya sunucu URL'si ya da vekil (proxy) yönlendirmesi hatalı olabilir. Portu hangi sürecin tuttuğunu kontrol edin ve yapılandırılmış sunucu URL'sini (temel yolu dahil) doğrulayın. ai-memory için boş bir port kullanıp istemcilerini tutarlı şekilde güncelleyin veya çakışan servisi taşıyın; ardından yerel bir kurulum için `ai-memory setup` çalıştırın. Aşağıdaki HTTP hatası özgün başlatma hatasıdır.
cli-http-launch-route-hint = { $value0 } uç noktası beklenen sağlık JSON'ını döndürdü, ancak yönetilen iş akışı isteğini reddetti. Sunucunun yönetilen iş akışlarını desteklediğini ve vekilin (proxy) bu yolu ve HTTP yöntemini ilettiğini kontrol edin. Aşağıdaki HTTP hatası özgün başlatma hatasıdır.
cli-http-server-response-empty = { $method } { $path }: sunucu { $status } döndürdü
cli-http-unexpected-json = bu komutla eşleşen bir JSON yanıtı bekleniyordu; sunucu uyumsuz bir yanıt döndürdü
cli-http-launch-response-hint = { $value0 } uç noktası beklenen sağlık JSON'ını döndürdü, ancak CLI yönetilen iş akışı yanıtını okuyamadı. İşlem tamamlanmış olabilir. Yeniden denemeden önce sunucu veya vekil (proxy) yanıtını inceleyin. Özgün yanıt ayrıntıları aşağıdadır.

cli-api-key-renamed-api-key = ✓ '{ $value0 }' API anahtarının adı '{ $value1 }' olarak değiştirildi

cli-api-key-renaming-api-credential = API kimlik bilgisi yeniden adlandırılıyor

cli-api-key-token-not-delivered = Sunucu '{ $value0 }' API anahtarı için bir belirteç oluşturdu, ancak yazılmadan önce stdout kapandı. Yeni bir belirteç almak için `ai-memory api-key rotate { $value0 }` çalıştırın.
cli-api-key-token-write-failed = Sunucu '{ $value0 }' API anahtarı için bir token verdi, ancak stdout'a yazılamadı. Yeni bir token almak için `ai-memory api-key rotate { $value0 }` komutunu çalıştırın.

cli-backfill-session-stopped-at-the-byte-limit = ai-memory: { $value0 } oturumu { $value1 }: { $value2 } olay içe aktarıldı ve { $value3 } baytlık backfill sınırında durduruldu; sonraki olaylar içe aktarılmadı

cli-backfill-session-stopped-at-the-event-limit = ai-memory: { $value0 } oturumu { $value1 }: { $value2 } olay içe aktarıldı ve { $value3 } olaylık backfill sınırında durduruldu; sonraki olaylar içe aktarılmadı

cli-backfill-session-stopped-at-the-page-limit = ai-memory: { $value0 } oturumu { $value1 }: { $value2 } olay içe aktarıldı ve { $value3 } sayfalık backfill sınırında durduruldu; sonraki olaylar içe aktarılmadı

cli-message-pop-stdout-closed = { $value0 } numaralı mesaj { $value1 }/{ $value2 } gelen kutusundan alındı, ancak yazılmadan önce stdout kapandı ve stderr'e de yazılamadı.

cli-message-pop-stdout-closed-copied-to-stderr = { $value0 } numaralı mesaj { $value1 }/{ $value2 } gelen kutusundan alındı, ancak yazılmadan önce stdout kapandı. Yukarıdaki stderr çıktısı tek kopyadır.
cli-message-pop-stdout-failed = { $value0 } mesajı { $value1 }/{ $value2 } gelen kutusundan alındı, ancak stdout'a yazılamadı ve stderr'e de yazılamadı.
cli-message-pop-stdout-failed-copied-to-stderr = { $value0 } mesajı { $value1 }/{ $value2 } gelen kutusundan alındı, ancak stdout'a yazılamadı. Yukarıda stderr'de gösterilen çıktı tek kopyadır.

cli-message-truncated-field = Sunucu { $value0 } alanını { $value1 } karakterden { $value2 } karaktere kısalttı.

cli-purge-project-registry-warning = Sunucu projeyi sildi, ancak istemci yerel checkout kaydını güncelleyemedi ({ $value0 }).

cli-purge-session-warning-transcript-files-remain = Uyarı: { $value0 } transkript dosyası okunamadı veya silinemedi ve bu oturuma ait metinleri hâlâ barındırıyor olabilir:

cli-redact-applied-heading = Güncel temizleyici (sanitizer) kurallarıyla maskelendi:

cli-redact-compacted = Veritabanı sıkıştırıldı: { $bytes } bayt dosya sistemine geri kazandırıldı.

cli-redact-complete = Tamamlandı: sunucunun görebildiği hiçbir içerik artık kurallarıyla (veya değerle) eşleşmiyor. Dönüştürülmüş (base64, sıkıştırılmış, bölünmüş) bir kopya tanınmaz.

cli-redact-file = { "  " }{ $kind } { $workspace }/{ $project }: { $path } ({ $lines } satır)

cli-redact-file-unreadable = { "  " }Okunamadı: { $workspace }/{ $project } ({ $kind })

cli-redact-files-heading = İndeks satırı olmayan wiki dosyaları:

cli-redact-incomplete-heading = Bir kopya kalmış olabilir (çıkış kodu 3):

cli-redact-kinds = Türler: { $kinds }

cli-redact-list-truncated = { "  " }Yukarıdaki liste kısaltıldı; sayılar tüm kayıtları içerir.

cli-redact-location = { "  " }{ $table } { $workspace }/{ $project }: { $record } ({ $redactions })

cli-redact-locations-heading = Konumlar:

cli-redact-locations-truncated = { "  " }Bu listenin gösterdiğinden daha fazla konum bulundu; yukarıdaki sayılar tümünü içerir.

cli-redact-name-item = { "  " }{ $table }.{ $column }: { $rows } satır

cli-redact-names-heading = Eşleşme içeren yollar, adlar ve anahtarlar (asla yeniden yazılmaz):

cli-redact-not-covered-heading = Bu komutun kapsamı dışında kalanlar:

cli-redact-not-covered-item = { "  " }- { $item }

cli-redact-nothing = Maskelenecek bir şey yok: güncel temizleyici (sanitizer) kuralları bu kapsamdaki hiçbir kayıtlı metinle eşleşmiyor.

cli-redact-page-failure = { "  " }Yeniden yazılmadı: { $workspace }/{ $project } { $path } ({ $reason }). Komutu tekrar çalıştırın.

cli-redact-pages-rewritten = { $count } canlı sayfa wiki üzerinden yeniden yazıldı.

cli-redact-preview-heading = Güncel temizleyici (sanitizer) kuralları şunları maskeleyecek:

cli-redact-reason-files-unreadable = { "  " }- bir projenin olay günlükleri veya öneri ek dosyaları okunamadı; wiki dizinini kontrol edip tekrar çalıştırın

cli-redact-reason-free-pages = { "  " }- eski baytlar bir sıkıştırma (--compact) yapılana kadar veritabanı dosyasında kalır

cli-redact-reason-git-history = { "  " }- wiki git geçmişi eski metni saklar (yeniden yazmak için docs/lifecycle-ops.md dosyasına bakın)

cli-redact-reason-git-history-unscanned = { "  " }- wiki git geçmişi tam olarak taranamadı

cli-redact-reason-matches-found = { "  " }- eşleşme bulundu; maskelemek için --confirm ile tekrar çalıştırın

cli-redact-reason-matches-remain = { "  " }- işlem sonrasında hâlâ eşleşme var; komutu tekrar çalıştırın

cli-redact-reason-names-match = { "  " }- bir yol, ad veya anahtar eşleşme içeriyor; ilgili öğeyi yeniden adlandırın veya silin

cli-redact-reason-raw-segments = { "  " }- raw/ altındaki yönetilen çalıştırma transkript parçaları eşleşme içeriyor

cli-redact-reason-wal-busy = { "  " }- bir okuyucu sıkıştırmanın tamamlanmasını engelledi, bu nedenle eski baytlar hâlâ veritabanı dosyasında; --compact ile tekrar çalıştırın

cli-redact-remaining = İşlem sonrasında hâlâ eşleşen: { $rows } satır, { $pages } canlı sayfa, { $files } dosya.

cli-redact-rotate = Maskeleme, sızmış bir kimlik bilgisini güvenli hale getirmez: anahtarı yenileyin (rotate).

cli-redact-table-line = { "  " }{ $table }: { $rows } satır, { $redactions } maskeleme, { $scanned } satır tarandı

cli-redact-to-apply = Hiçbir şey değiştirilmedi. Uygulamak için:

cli-redact-uncovered-heading = Bu komutun bulduğu ancak yeniden yazmadığı kopyalar:

cli-redact-uncovered-item = { "  " }{ $store }: { $path }

cli-redact-uncovered-truncated = { "  " }Bu listenin gösterdiğinden daha fazla kopya bulundu.

cli-redact-value-terminal = --value-stdin değeri standart girdiden okur ve ekrana yazılmaması için terminali reddeder. Değeri örneğin parola yöneticinizden boru (pipe) ile aktarın.

cli-redact-value-unreadable = --value-stdin değeri standart girdiden okuyamadı.

cli-show-renamed-checkout-needs-the-server = { $value0 }/{ $value1 } proje kimliği ile seçildi çünkü checkout işaretçisi hâlâ { $value2 } adını taşıyor. Bu checkout'ta `ai-memory run` gibi, kimlik tabanlı başlatma erişilebilir bir sunucu gerektirir; sunucuyu başlatıp tekrar deneyin.

cli-user-password-not-delivered = Sunucu '{ $value0 }' kullanıcısı için geçici bir parola belirledi, ancak yazılmadan önce stdout kapandı. Yeni bir parola almak için `ai-memory user reset-password { $value0 }` çalıştırın.
cli-user-password-write-failed = Sunucu '{ $value0 }' kullanıcısı için geçici bir parola belirledi, ancak stdout'a yazılamadı. Yeni bir parola almak için `ai-memory user reset-password { $value0 }` komutunu çalıştırın.

cli-workstream-search-ignored-cursor = Sunucu --before-sequence konumunda veya sonrasında olaylar döndürdü. Daha eski olaylarda gezinmek için sunucuyu güncelleyin.
