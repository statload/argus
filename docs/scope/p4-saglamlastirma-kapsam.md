# P4: sağlamlaştırma ve kurulum kapsamı

Kaynak: sahibinin 2026-11-13 tarihli listesi. Maddeler onun yazdığı gibidir; sıra ve öncelikler de onundur.
Canlı iş sırası `backlog.md` bölüm E'dir; bu belge maddelerin tam metnidir. Bir madde ancak "Bitti sayılması"
ölçütü kanıtlanınca kapanır.

Etiketler: **Kontrol** = var olanı gerçek ortamda doğrula; **Ekle** = yok, yapılacak; **Güçlendir** = var ama
yetersiz; **Düzelt** = bilinen hata; **Ölç** = sayıyla cevapla.

## G1. Mevcut durumun ve destek kapsamının netleştirilmesi — P0

- Kontrol: README, STATUS, backlog ve paket sürümlerini eşitlemek. Aynı iş için eski "denenmedi" notlarıyla yeni doğrulama kayıtları birlikte bulunuyor.
- Ekle: Her özellik için ayrı durumlar: uygulandı, otomatik testli, gerçek framework build'inde testli, cihazda testli, üretimde gözlendi.
- Ekle: Desteklenen Next, Node, Expo, React Native, Hermes, tRPC, BullMQ ve işletim sistemi sürümlerinin açık matrisi.
- Kontrol: SNK entegrasyonlarının gerçek durumu; özellikle son kayda göre Android'den Argus'a teslimat hâlâ doğrulanmamış.
- Ekle: Her açık işe kanıt bağlantısı ve tamamlanma ölçütü.

Bitti sayılması: Bir kullanıcı kendi sürümlerinin desteklenip desteklenmediğini ve neyin gerçekten doğrulandığını tek tablodan anlayabilmeli.

## G2. Uygulamaya kurulumun kolaylaştırılması — P0

Mevcut `argus-build init` iyi bir başlangıç; Expo/RN'de çoğunlukla yapılacakları yazdırıyor, bağımlılıkları kurmuyor ve karmaşık config biçimlerini kullanıcıya bırakıyor (`packages/build-tools/src/init.ts`).

- Güçlendir: Monorepo içinde uygulama seçimi; Next, Expo, Node ve kullanılan paket yöneticisini algılama.
- Ekle: Tek akışta bağımlılık kurulumu, config düzenleme ve doğrulama; otomasyona uygun etkileşimsiz seçenekler.
- Güçlendir: `--dry-run`, anlaşılır diff, ikinci çalıştırmada değişiklik üretmeme ve yapılan değişiklikleri geri alma.
- Güçlendir: Mevcut Next/Metro/Expo eklentileriyle güvenli birleşme; karmaşık config'i regex ile tahmin ederek değiştirmeme.
- Ekle: Next + tRPC, Node + BullMQ, Expo Router için hazır entegrasyon seçenekleri.
- Güçlendir: Tek imajın farklı ortamlarda kullanılabilmesi için runtime browser DSN yolunu kurulum şablonuna taşıma.
- Kontrol: Public ingest DSN'i ile upload/admin anahtarlarının ayrılması; özel anahtarların client bundle'a girmemesi.
- Ekle: Kurulum sonunda test hatası üretme, sunucuda bulunduğunu doğrulama ve issue bağlantısını gösterme.

Bitti sayılması: Argus'u bilmeyen biri temiz bir örnek uygulamadan ilk kaynak satırı çözülmüş hataya dokümanda gizli adımlar aramadan ulaşabilmeli.

## G3. Paketleme ve SDK yayınları — P0

- Kontrol: Paketlerin birbirleriyle uyumlu sürümlerde yayınlanması; `workspace:*` bağımlılıklarının yayımlanan pakette gerçek sürümlere dönüşmesi.
- Ekle: Workspace bağlantıları olmadan, gerçek `.tgz` paketlerini temiz projelere kuran testler.
- Kontrol: ESM/CJS exports, TypeScript tipleri, Metro çözümlemesi, isteğe bağlı bağımlılıklar ve tree-shaking.
- Kontrol: Expo paketindeki iOS framework ve Android ABI dosyalarının eksiksizliği; tüketicinin Rust derlemesine ihtiyaç duymaması.
- Güçlendir: npm Trusted Publisher kurulumunu tamamlamak ve mevcut OIDC yayın akışını gerçek yayınla doğrulamak (`.github/workflows/publish.yml`).
- Ekle: Kısmen başarısız yayını güvenle sürdürebilme; paketlerden bazıları çıkıp diğerleri çıkmadığında açık durum raporu.
- Ekle: Önce aday sürüm, temiz projelerde test, ardından kararlı sürüme geçiş.
- Ekle: Otomatik changelog, yükseltme notları, SDK–sunucu protokol uyumluluk tablosu ve paket boyutu takibi.
- Güçlendir: Native çekirdeği kapatan uygulamanın final binary'sine gereksiz dosya eklenmediğini ölçmek.

Bitti sayılması: npm'den kurulan paketlerle yapılan gerçek build, monorepo içindeki build ile aynı davranmalı.

## G4. Sunucu kurulumu, güncelleme ve kurtarma — P0

- Kontrol: Mevcut installer'ı (`deploy/install.sh`) boş Linux makinelerde hem arm64 hem amd64 üzerinde çalıştırmak.
- Ekle: Docker/Compose, DNS, port, disk, bellek ve dosya izinleri için kurulum öncesi kontrol.
- Güçlendir: Installer, Compose ve container imajını aynı sabit sürüme bağlamak; `main` ve `latest` kombinasyonundan kaynaklanabilecek uyumsuzluğu kaldırmak.
- Güçlendir: Kurulum sonunda TLS, giriş, test event'i, worker işleme ve artifact çözümlemesini birlikte doğrulamak.
- Ekle: Güncelleme öncesi yedek, migration önkontrolü ve sürüm uyumluluğu raporu.
- Ekle: Başarısız güncellemede izlenecek kurtarma yolu; veritabanı migration'ının eski binary'ye dönmeye izin verip vermediğini açıkça belirtmek.
- Kontrol: Yedekten gerçek geri yükleme; veritabanı, artifact ve silinmiş kullanıcı kayıtlarının tutarlılığı.
- Ekle: İlk kurulumdan sonra yedekleme ve disk alarmını kolayca etkinleştirme.

Bitti sayılması: Temiz makinede kurulum, ikinci kez çalıştırma, güncelleme ve ayrı ortama geri yükleme testlerinin tamamı geçmeli.

## G5. Entegrasyon teşhisi ve sağlık kontrolü — P0

Mevcut `doctor` üzerine uygulama tarafını da kapsayan bir kontrol:

- DSN doğru mu, sunucuya erişiliyor mu?
- SDK gerçekten çalışıyor mu, birden fazla kez mi kurulmuş?
- Release/build/OTA kimliği var mı?
- Doğru artifact yüklenmiş mi?
- Browser → backend trace bağlantısı kuruluyor mu?
- Native modül uygulamada mevcut mu?
- Kalıcı kuyruk çalışıyor mu, olay düşürüyor mu?
- Worker gecikiyor mu, işler dead-letter'a gidiyor mu?

Bitti sayılması: Kullanıcı "Argus neden hatayı göstermiyor?" sorusuna düzeltme adımı içeren somut bir rapor almalı.

## G6. Expo ve React Native crash yakalama — P0

- Kontrol: Handled/unhandled JS exception, promise rejection, React boundary ve fatal JS senaryoları.
- Kontrol: JS başlamadan oluşan native crash'in build ve process kimliğiyle saklanması.
- Kontrol: Aynı fatal JS hatasının native wrapper'ının ikinci issue oluşturmaması.
- Kontrol: Offline crash → birden fazla yeniden açılış → online → tek kayıt.
- Kontrol: ACK kaybı, gönderim sırasında uygulamanın öldürülmesi, dolu disk ve bozuk kuyruk dosyası.
- Kontrol: Crash anındaki kullanıcı/oturumun korunması; sonraki açılışta farklı kullanıcıya bağlanmaması.
- Güçlendir: Native kayıtların `beforeSend`, temizleme ve izin politikalarıyla tutarlı davranması.
- Kontrol: SQLite/MMKV ve Rust core açık/kapalı kombinasyonlarında kalıcılık ve davranış eşitliği.
- Ekle: Fiziksel iPhone ve farklı Android üreticileri üzerinde Release build matrisi.
- Güçlendir: OOM, ANR, watchdog, force-stop ve normal process kapanışını desteklenen platformlarda doğru sınıflandırmak; elde edilemeyen stack'i açıkça belirtmek.
- Değerlendir: JS hiç başlayamıyorsa native gönderim; bunu gizlilik kancaları ve teslimat sahipliğiyle birlikte tasarlamak.

Bitti sayılması: Yakalanması desteklenen senaryoların tamamı gerçek cihazda doğru kimlikle, doğru sınıflandırmayla ve tek occurrence olarak görünmeli.

## G7. Source map, native semboller ve OTA doğruluğu — P0

- Kontrol: Hermes bytecode offset ve composed source map doğruluğu.
- Kontrol: Aynı native build üzerindeki OTA A, OTA B ve rollback'in kendi artifact'ını kullanması.
- Kontrol: EAS Build/Update, yerel build ve yeniden paketleme yolları.
- Kontrol: iOS dSYM UUID, Android R8 mapping ve ELF build kimliklerinin kesin eşleşmesi.
- Kontrol: Inline frame, minified fonksiyon adı, async stack ve monorepo kaynak yolları.
- Kontrol: Eksik, yanlış veya bozuk map'in yanlış kaynak satırı üretmemesi.
- Güçlendir: Artifact'tan önce gelen event'in artifact yüklenince yeniden çözülmesi.
- Ekle: Artifact teşhis raporu: hangi kimlikle arandı, hangisi bulundu, neden reddedildi?
- Güçlendir: Expo/Metro artifact yüklemesini build/update sürecine kolay bağlamak.
- Kontrol: Public deploy çıktısında source map kalmaması; yükleme hatası için açık warn/fail politikası.
- Güçlendir: Büyük/bozuk artifact işlemeyi süre ve bellek sınırlarıyla izole etmek.

Bitti sayılması: Kontrollü fixture'larda doğru dosya/satır elde edilmeli; çözülemeyen her durumda neden görünmeli.

## G8. Next.js ve tarayıcı desteği — P0/P1

- Kontrol: App Router, RSC, SSR, route handler, server action, streaming ve React boundary yolları.
- Kontrol: Webpack, Turbopack, standalone ve `serverExternalPackages` kombinasyonları; bazıları mevcut belgelerde doğrulanmış, bunları kalıcı regresyon testine çevirmek.
- Kontrol: Node ve Edge kapsamı; desteklenmeyen yeteneklerin açık raporlanması.
- Güçlendir: Hydration, chunk yükleme ve navigation hatalarının doğru build'e bağlanması.
- Kontrol: Chrome, Safari ve Firefox'ta unload, `sendBeacon`, keepalive, storage engeli ve offline davranışı.
- Kontrol: Aynı hatanın framework ve global handler tarafından iki kez sayılmaması.
- Güçlendir: CSP/CORS, runtime DSN ve statik sayfa davranışlarının kurulumda açıklanması.
- Kontrol: Web Vitals ve route ölçümlerinin uygulama davranışını bozmaması.

Bitti sayılması: Desteklenen her çalıştırma biçiminde gerçek production build'den kaynak satırına kadar otomatik test bulunmalı.

## G9. tRPC desteği — P0/P1

- Kontrol: HTTP batch içindeki prosedürlerin ayrı span ve hata bağlamına sahip olması.
- Kontrol: Eşzamanlı isteklerde kullanıcı, operasyon ve trace bilgilerinin birbirine karışmaması.
- Güçlendir: Beklenen doğrulama/yetki/iş kuralı hataları için uygulamanın ayarlayabileceği sınıflandırma.
- Kontrol: `TRPCError.cause` zincirinin ve asıl hata kaynağının korunması.
- Güçlendir: İstemci hatasını doğru response/request üzerinden backend çağrısına bağlamak.
- Kontrol: Retry, abort, timeout, bağlantı kesilmesi ve response gövdesi ayrıştırma hataları.
- Ekle: Desteklenecekse subscription/WebSocket için açık yaşam döngüsü ve testler.
- Kontrol: Input/context temizliği; token, şifre veya kişisel veri sızıntısı olmaması.
- Güçlendir: HTTP, tRPC middleware ve uygulama capture'ı arasındaki çift kayıtları önlemek.

Bitti sayılması: Çok sayıda eşzamanlı batch içinde her hata doğru prosedüre, kullanıcıya ve backend nedenine bağlanmalı.

## G10. BullMQ, Node ve bağımlılık izleme — P0/P1

- Kontrol: İşin enqueue → attempt → retry → completion/failure zinciri.
- Güçlendir: İş kimliği, mantıksal yürütme ve deneme kimliklerinin ayrılması.
- Kontrol: stalled, worker error, process kill, Redis kesintisi ve gecikmiş işler.
- Kontrol: Cron kaçırma, timeout, recovery ve çakışan çalışmalar.
- Kontrol: Node fatal hata yakalamanın gerçek çıkış kodunu ve crash davranışını koruması.
- Kontrol: Serverless/ephemeral disk ortamlarında flush sınırları.
- Güçlendir: PostgreSQL/Redis/HTTP hatalarının nedensellik ve performans bağlamı.
- Kontrol: SNK'de kullanılan gerçek veri katmanı üzerinden instrumentasyon; desteklenmeyen driver/stream yollarını açıkça belirtmek.
- Kontrol: SQL literal, bind parametresi ve Redis key temizliği.
- Ekle: Bağımlılık hata oranı/gecikmesi için alarm ve inceleme ekranı.

Bitti sayılması: Gerçek Redis/Postgres/BullMQ ile arıza enjekte edildiğinde doğru zincir görülmeli; uygulamanın retry ve hata semantiği değişmemeli.

## G11. Sunucu ve worker güvenilirliği — P0

- Düzelt: Migration kontrolünü yalnız en yüksek sürümden çıkarıp beklenen migration kümesi ve checksum doğrulamasına geçirmek.
- Güçlendir: Worker'ın biten işler yerine hemen yeni iş alması.
- Ekle: Triage, symbolication, alarm ve normal event işleri için ayrı eşzamanlılık sınırları ve adil kapasite paylaşımı.
- Güçlendir: Bakım/retention işlerinin normal işlemeyi uzun süre durdurmaması.
- Kontrol: Lease kaybı, heartbeat kesintisi, retry, poison job ve kapanış davranışı.
- Güçlendir: Dead-letter inceleme, hata nedeni ve güvenli yeniden çalıştırma.
- Ayır: Worker'ın kullandığı uygulama mantığını HTTP server crate'inden çıkarmak.
- Kontrol: Quota'dan önce/sonra dedup davranışı; ACK kaybı tekrarının yanlış "veri düştü" sayımı üretmesi.
- Kontrol: Bellekte biriken sayaçların sert kapanışta kaybı ve hangi değerlerin onarılabildiği.
- Güçlendir: Çok süreçli quota gerekiyorsa global sınır tasarımı; mevcut süreç başına sınırı açık göstermek.

Bitti sayılması: Restart, kill, yavaş iş ve DB kesintisi testlerinde event kaybı/çift etki olmamalı; uzun işler diğer iş türlerini aç bırakmamalı.

## G12. Nedensellik, coverage ve veri kalitesi — P1

- Ekle: Geç gelen span/event için sınırlı ve idempotent yeniden nedensellik değerlendirmesi.
- Kontrol: Cihaz/server saat farkının yanlış bağlantı üretmemesi.
- Güçlendir: Retention nedeniyle kaybolan kanıtın görünür olması.
- Güçlendir: SDK health raporlarıyla kuyruk, recorder ve gönderim kayıplarını daha doğru açıklamak.
- Ekle: Olay anındaki örnekleme/politika bilgisini korumak; geçmişi bugünkü ayarla yorumlamamak.
- Kontrol: `high` coverage durumunun gerçek vakalarla kalibrasyonu; bilinmeyen kaybın "tam veri" gibi sunulmaması.
- Kontrol: Session/operation sınırları, login/logout, paralel işlemler ve kullanıcı silme.
- Güçlendir: Recorder'daki önemli adımların yoğun console/network trafiği altında korunması.

Bitti sayılması: Eksik kanıtla yapılan çıkarımın sınırı API, MCP, panel ve handoff'ta aynı görünmeli.

## G13. İş akışları, release ve düzeltme doğrulaması — P1

- Güçlendir: Teklif verme, ilan yayınlama gibi akışlar için kolay operasyon API'si ve örnek tarifler.
- Kontrol: Başlangıç, adım, sonuç, geç sonuç ve sıra dışı teslimatta tek doğru run.
- Tamamla: Sonuç event'inde başlangıç zamanı ve server span'lerinde normalize route bilgisi.
- Ekle: Toplam hata oranı düşük kalsa bile yeni kritik hata kodunun ortaya çıkmasını tespit etmek.
- Güçlendir: Tekrarlanan istatistiksel değerlendirmelerde yanlış alarm kontrolü.
- Kontrol: Kademeli yayında kullanıcı kitlesi farkı, zaman dilimleri ve örnekleme etkileri.
- Güçlendir: Flag karşılaştırmalarında zaman ve exposure kapsamı.
- Kontrol: Fix verification'ın yalnız yeterli ve ilgili trafikle `verified` demesi.
- Güçlendir: Akış zaman aşımı ayarları ve neden seçildiğinin açıklanması.
- Kontrol: Performance issue'larının alarm seviyesi nedeniyle fark edilmeden kalmaması.

Bitti sayılması: Gerçek regresyon, genel backend kesintisi, düşük trafik ve telemetry kaybı birbirinden ayrılabilmeli.

## G14. Ajanlar, handoff ve yeniden üretme — P1

- Kontrol: Triage'ı gerçek sağlayıcıyla çalıştırmak; bütçe ve kullanım kayıtlarını doğrulamak.
- Ekle: Gerçek arızalardan değerlendirme seti: doğru kök neden, yanlış yönlendirme, kanıt doğruluğu, süre ve maliyet.
- Güçlendir: Yetersiz kanıtta cevap vermeme ve çelişen kanıtı açık sunma.
- Kontrol: Prompt injection ve tenant/proje sınırları.
- Güçlendir: Şüpheli commit sıralamasında gerçek fonksiyon sınırları; mevcut satır yakınlığını doğru etiketlemek.
- Kontrol: Büyük repo, sığ klon, monorepo ve eksik build geçmişi.
- Kontrol: Repro tariflerini bir insan veya ajanla gerçekten uygulamak.
- Ekle: Locale, timezone, browser ve mobil bağlantı durumu gibi eksik yeniden üretme bağlamları.
- Güçlendir: Çalıştırılabilir teste dönüşüm için uygulamaya özel selector/fixture eşlemesi; başarı kanıtlanmadan "reproduced" dememek.
- Kontrol: Fix runner'ı gerçek deneme reposunda ve Linux sandbox'ında doğrulamak.
- Güçlendir: PR → merge → deploy → verification bağlantısını CI'dan otomatik beslemek.

Bitti sayılması: Ajan çıktısının kalitesi gerçek vakalarla ölçülmeli; oluşturulan düzeltmenin test ve yayın sonrası sonucu izlenebilmeli.

## G15. Panel ve günlük kullanım — P1

- Ekle: Tek inceleme ekranında etki, kök neden adayları, stack, trace, bağımlılıklar ve eksik kanıt.
- Ekle: Nedensellik grafiğinde kanıtlı/tahmini bağlantıların ayrı görünümü.
- Ekle: Akış sağlığı, terk edilen işlemler ve son görülen adımlar.
- Ekle: Release benimsenmesi, regresyonlar, karşılaştırma ve düzeltme doğrulaması.
- Ekle: Şüpheli commit, sahiplik, handoff ve fix attempt görünümü.
- Ekle: Kota/örnekleme ayarları, düşen olaylar ve artifact sağlık ekranı.
- Güçlendir: Alarm düzenleme, test gönderimi ve teslimat geçmişi.
- Kontrol: Boş veri, eksik veri, süresi dolmuş event ve yetki hatalarında anlaşılır ekranlar.
- Kontrol: Gerçek API ile kullanım, klavye erişimi, responsive davranış ve büyük listeler.

Bitti sayılması: Bir arızayı incelemek için kullanıcının API çağrısı yazması gerekmemeli.

## G16. Performans, maliyet ve operasyon — P0/P1

- Ölç: `fsync` açık, dolu tablolar ve gerçek trafik karışımıyla ingest/worker/query performansı.
- Ölç: Yoğun crash, büyük artifact ve triage yükünün aynı anda etkisi.
- Ölç: Event başına disk, indeks, WAL, artifact ve backup büyümesi.
- Ölç: SDK'nın cold start, frame süresi, bellek, batarya ve ağ etkisi.
- Kontrol: Uzun mobil oturumlar ve uzun yaşayan Node worker'larında bellek büyümesi.
- Ekle: Job türüne göre bekleme/işleme süresi, başarısızlık, lease kaybı ve dead-letter metrikleri.
- Ekle: Disk dolması, worker geriliği, artifact hataları ve yedek başarısızlığı için işletme alarmları.
- Güçlendir: Kapasite raporu ve ölçülmüş verilere dayanan saklama/örnekleme önerileri.

Bitti sayılması: "Bu sunucu ne kadar trafik taşır ve ne zaman büyütmeliyim?" sorusu ölçüme dayalı cevaplanmalı.

## G17. Güvenlik ve gizlilik doğrulaması — P0

- Kontrol: Yeni tablolar ve endpoint'ler dahil tenant izolasyonu.
- Kontrol: API, MCP, bundle, repro ve triage çıktılarında veri temizliği.
- Kontrol: Kullanıcı silme, geç offline yükleme ve yedekten dönüş sonrası silme işlemleri.
- Kontrol: Artifact parsing sınırları, upload yetkisi ve webhook hedef doğrulaması.
- Güçlendir: Anahtar yenileme/iptal ve hassas yönetim işlemlerinin kayıtları.
- Kontrol: Public ingest anahtarlarının kötüye kullanımında kaynak sınırları.
- Kontrol: Paket ve imajlarda yanlışlıkla secret, test verisi veya gereksiz kaynak bulunmaması.

Bitti sayılması: Desteklenen veri yollarında aynı gizlilik ve yetki kuralları uygulanmalı.

## G18. Sentry ile gerçek karşılaştırma — P1

- Aynı uygulama commit'i, cihaz, build ve eşdeğer ayarlarla karşılaştırma.
- SDK'ların birbirini etkilememesi için gerektiğinde ayrı build'ler.
- Gerçek SNK vakaları ile kontrollü crash/timeout/OTA/batch senaryoları.
- Yakalama oranı, doğru dosya/satır, çift issue, trace bağlantısı ve teşhis süresi.
- SDK yükü, veri hacmi ve işletme maliyeti.
- Her başarısız senaryonun kalıcı regresyon testine dönüşmesi.

## G19. Keşfet → öner → doğrula — sahibinin "eklememiz gereken önemli parça" dediği

Olay geldikten sonraki analiz, olayın doğru toplanmasını sağlayan keşif ve kurulum tarafından daha gelişmiş. Bu
açığı kapatmak hem kurulum kolaylığını hem analiz kalitesini yükseltir. G2 ve G5'in üstüne oturur.

Örnek çıktı: "Next + tRPC + BullMQ buldum. Üç worker girişinden ikisi bağlı. Mobilde native crash modülü var ama
artifact yükleme adımı eksik. Teklif oluşturma prosedürünü kritik akış olarak izlemeni öneriyorum."

- Kod keşfi: Paketler, entrypoint'ler, router'lar, procedure'ler, queue/worker tanımları ve build ayarlarını bulmak.
- Entegrasyon önerisi: Eksik yerlere uygulanabilir değişiklik hazırlamak. İş akışlarının anlamını tahmin olarak sunmak; her mutation'ı otomatik "kritik işlem" saymamak.
- Çalışma zamanı doğrulaması: Test isteği/hatasıyla gerçekten event geliyor mu, trace birleşiyor mu, source map çözülüyor mu kontrol etmek.

Bitti sayılması (benim önerim, sahibi yazmadı): SNK monoreposunda çalıştırıldığında bağlı / bağlı olmayan girişleri doğru saymalı, önerdiği değişiklik uygulanınca doğrulama adımı yeşile dönmeli, tahmin ettiği her şeyi tahmin diye etiketlemeli.
