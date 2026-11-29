# Mood: Çok katmanlı müzik sistemi planı

> Durum: taslak, 29 Kasım 2026. Her aşama bitince bu belge güncellenir.
>
> **Öncelik (kullanıcı kararı):** asıl hedef Spotify ve YouTube'u tek uygulamada birlikte kullanmak. Kullanıcının yerel müzik dosyası yok. Sıra: 0 → 1 → 3 (YouTube) → 5 (birleşik deneyim) → 6. Aşama 2 (yerel dosyalar) ve 4 (ev sunucuları) isteğe bağlı olarak sonraya kaldı.

## 1. Amaç

Mood bugün yalnızca Spotify'a bağlı. Hedef, arayüzü, sırayı, karışımları ve DJ motorunu **kaynaktan bağımsız** bir çekirdeğe taşımak. Müzik kaynakları bu çekirdeğe takılan **katmanlar** olacak:

| Katman | Ses | Kalite | Üst üste geçiş | Dağıtılabilirlik |
|---|---|---|---|---|
| **Spotify** (Soloist) | Soloist çalar | 160 kbps | Hayır (Spotify politikası) | İzin listesi (geliştirici modu) |
| **Yerel dosyalar** (FLAC/ALAC/MP3/AAC/Opus) | Mood çözer | **Kayıpsız** | **Evet** | Serbest |
| **Ev sunucusu** (Jellyfin, Navidrome/Subsonic) | Mood çözer | **Kayıpsız** | **Evet** | Serbest |
| **YouTube / YouTube Music** | YouTube'un resmi gömülü oynatıcısı | YouTube'un verdiği | Evet (Spotify ile değil) | YouTube API koşullarıyla |

Kullanıcı açısından sonuç:

- **Tek kütüphane, tek arama, tek sıra.** Bir Spotify şarkısının ardından bir YouTube canlı kaydı, ardından kendi FLAC dosyan çalabilir.
- **Akıllı yedek.** Spotify'da kaldırılmış ya da bölgede kapalı bir şarkı başka bir kaynakta bulunup çalınır.
- **Kayıpsız ve gerçek DJ geçişleri** (üst üste binen, tempo uyumlu), Spotify dışındaki kaynaklarda.

## 2. Kurallar (her aşamada geçerli)

1. **Spotify:** ses yalnızca Soloist ile çalınır. Spotify içeriği başka bir sesle **üst üste bindirilmez** veya karıştırılmaz (Developer Policy). Kopya korumasına dokunulmaz, kayıt yapılmaz.
2. **YouTube:** yalnızca resmi IFrame oynatıcısı ve YouTube Data API kullanılır. Ses ayrıştırılmaz, indirilmez, reklam ve görüntü gizlenmez. Oynatıcı görünür kalır. yt-dlp, ytmusicapi ve benzeri araçlar **kullanılmaz**. (Ayrıntılı koşullar 3. aşamanın başında yeniden okunacak.)
3. **Yerel dosyalar ve ev sunucuları:** kullanıcının kendi içeriği; her türlü işleme serbest (EQ, çapraz geçiş, normalizasyon).
4. **Performans anayasası:** boşta %1'in altında CPU; çalarken (görselleştirici kapalı) %5'in altında; bellek 200 MB'ın altında. Her aşamanın sonunda ölçülür.

## 3. Mimari

### 3.1 Katmanlar

```
┌──────────────────────────── Arayüz (egui) ────────────────────────────┐
│ sayfalar · Şimdi Çalıyor · menüler · ayarlar                          │
├──────────────────────────── Çekirdek ─────────────────────────────────┤
│ Kütüphane dizini · Birleşik arama · Ortak sıra (Queue) · Karışımlar   │
│ Eşleştirici (Matcher) · İstatistikler · DJ motoru (geçiş planlayıcı)  │
├────────────── Oynatma yönlendiricisi (PlaybackRouter) ────────────────┤
│  hangi şarkı hangi motorda çalar, geçişleri kim yapar                 │
├───────────────┬────────────────────┬───────────────────┬──────────────┤
│ SpotifySource │ LocalSource        │ ServerSource      │ YouTubeSource│
│ Web API +     │ dosya tarama +     │ Jellyfin/Subsonic │ Data API +   │
│ Soloist       │ AudioEngine        │ + AudioEngine     │ IFrame/WebView2│
└───────────────┴────────────────────┴───────────────────┴──────────────┘
                     │  AudioEngine (Mood'un kendi ses motoru)
                     │  symphonia (çözme) → mikser (2 kanal, crossfade)
                     │  → EQ / ReplayGain → cpal (WASAPI, paylaşımlı/özel)
```

### 3.2 Ortak veri modeli

```rust
/// Her şarkı nereden gelirse gelsin aynı yapıda.
pub struct Track {
    pub id: TrackId,              // (SourceKind, yerel kimlik) – ör. (Spotify, "spotify:track:…")
    pub title: String,
    pub artists: Vec<ArtistRef>,  // (ad, kaynak kimliği)
    pub album: Option<AlbumRef>,
    pub duration_ms: u64,
    pub artwork: Artwork,         // url | yerel dosya | gömülü
    pub isrc: Option<String>,     // kaynaklar arası eşleştirme için (Spotify ve tag'ler verir)
    pub quality: Quality,         // Lossy{kbps} | Lossless{bits, hz} | Unknown
    pub playable: bool,
}

pub enum SourceKind { Spotify, Local, Jellyfin, Subsonic, YouTube }
```

Bugünkü `TrackRow` bu yapıya dönüşür; Spotify'a özel alanlar (eklenme tarihi, explicit) kaynak tarafında kalır.

### 3.3 Kaynak arayüzü

```rust
pub trait Source: Send + Sync {
    fn kind(&self) -> SourceKind;
    fn status(&self) -> SourceStatus;                 // bağlı / giriş gerekli / hata
    fn search(&self, q: &str, limit: usize) -> Result<SearchPage>;
    fn library(&self) -> Result<LibraryIndex>;        // listeler, albümler, beğeniler
    fn tracks(&self, coll: &CollectionId) -> Result<Vec<Track>>;
    fn engine(&self) -> EngineKind;                   // Soloist | Native | YouTubeEmbed
    fn capabilities(&self) -> Caps;                   // like, playlist_edit, overlap_ok, lossless…
}
```

`Caps.overlap_ok` Spotify için her zaman `false`'tur; DJ motoru bunu okuyup üst üste geçiş yapıp yapmayacağına karar verir.

### 3.4 Oynatma yönlendiricisi

- **Ortak sıra** Mood'da tutulur, Soloist'te değil.
- Ardışık Spotify şarkıları tek bir `play_uris` grubu olarak Soloist'e verilir. Spotify kendi içinde boşluksuz çalar ve Spotify Connect (telefondan kontrol) çalışmaya devam eder.
- Grup bitince ya da sıradaki şarkı başka bir kaynaktansa yönlendirici devreye girer:
  - **Spotify → başka kaynak:** Spotify'ın sonu kısılır, durur; diğer motor alçaktan başlar (üst üste binme yok).
  - **Yerel/sunucu ↔ yerel/sunucu/YouTube:** gerçek çapraz geçiş, tempo ve vuruş uyumlu.
- Bitişi algılamak için: Soloist'in konum ve olay akışı (track_changed, status), yerel motorun kendi sayacı, YouTube'un `onStateChange` olayı.

### 3.5 Mood'un kendi ses motoru (AudioEngine)

- **Çözme:** `symphonia` (FLAC, ALAC, WAV, MP3, AAC, Vorbis, Opus). Saf Rust, hızlı.
- **Çıkış:** `cpal` ile WASAPI. İsteğe bağlı **özel mod** (exclusive): bit-perfect, Windows mikserini atlar.
- **Mikser:** iki çalma kanalı (A/B) ile gerçek çapraz geçiş; eşit güç eğrisi; vuruş eşleme için örnek düzeyinde zamanlama.
- **İşleme zinciri:** ReplayGain veya ölçülmüş yükseklik → 10 bantlı parametrik EQ → yumuşak sınırlayıcı.
- **Boşluksuz çalma:** sonraki dosya önceden açılıp tampona alınır.
- **Örnekleme hızı:** dosyanın hızında çıkış (44,1/48/96 kHz); gerekirse yüksek kaliteli yeniden örnekleme (`rubato`).
- Bugünkü DJ motorunun ölçümleri (tempo, enerji, sessizlik) bu motorda **doğrudan PCM'den** yapılır; daha doğru ve daha ucuz.

### 3.6 Eşleştirici (kaynaklar arası aynı şarkı)

1. **ISRC** eşleşmesi (Spotify `external_ids.isrc` ve dosya etiketleri): kesin.
2. Yoksa: normalize edilmiş başlık + ilk sanatçı + süre (±3 sn) ile puanlama.
   - "(Remastered)", "- Radio Edit" gibi ekler ayıklanır.
   - YouTube'da "Official Audio" ve "Topic" kanalı tercih edilir.
3. Sonuçlar önbelleğe alınır (`matches.json`); kullanıcı yanlış eşleşmeyi düzeltebilir.

Kullanım yerleri: akıllı yedek, tek aramada tekrarları birleştirme, "bu şarkının kayıpsız sürümü kütüphanende var" rozeti.

### 3.7 Kütüphane dizini

- Tüm kaynakların listeleri, albümleri ve şarkıları tek bir yerel dizinde: SQLite (`rusqlite`, bundled).
- Yerel klasörler `notify` ile izlenir; etiketler `lofty` ile okunur; kapaklar gömülü resimden veya `cover.jpg`'den alınır.
- Arama bu dizin üzerinden anında yapılır; Spotify ve YouTube'a yalnızca dizinde olmayanlar için gidilir.

## 4. Aşamalar

### Aşama 0: Hazırlık (yarım gün)

- Ayarlarda yeni **"Kaynaklar"** bölümü: kaynakları açıp kapatma, durum, giriş.
- Performans ölçüm betiği (her aşamanın sonunda aynı ölçüm).

**Bitti sayılır:** ayarlarda bölüm var; ölçüm betiği çalışıyor.

### Aşama 1: Çekirdeği katmanlara ayırmak (2–3 gün)

- `Track`, `Source`, `Caps` tiplerini eklemek; `TrackRow`'u `Track`'a taşımak.
- Mevcut Spotify kodunu `SpotifySource` arkasına almak (webapi.rs ve soloist.rs).
- **Ortak sıra** ve **PlaybackRouter**: şimdilik yalnızca Spotify ile; sıra Mood'da tutulur.
- DJ motorunu "geçiş planlayıcı" ve "motor" diye ikiye ayırmak; planlayıcı `Caps.overlap_ok`'a bakar.

**Bitti sayılır:** uygulama dışarıdan bugünkü gibi çalışıyor; tüm testler geçiyor; sıra, beğeni ve listeler yeni katmanın üstünden geliyor.
**Risk:** büyük bir yeniden düzenleme. Önlem: küçük adımlar, her adımda derleme, Spotify akışını elle doğrulama.

### Aşama 2: Yerel dosyalar ve Mood ses motoru (4–6 gün)

1. AudioEngine: symphonia + cpal, tek kanal çalma, ileri sarma, ses seviyesi, cihaz seçimi.
2. Klasör ekleme ve tarama, etiketler, kapaklar, SQLite dizini; Kütüphane'de **"Dosyalarım"** sekmesi.
3. Mikser A/B ile gerçek çapraz geçiş; mevcut "Geçiş süresi" ayarı bu kaynakta üst üste bindirme olarak çalışır.
4. ReplayGain, ses dengeleme, boşluksuz çalma.
5. EQ (10 bant, hazır ayarlar: Bas, Vokal, Akustik…) ve **özel mod (bit-perfect)** seçeneği.
6. Şimdi Çalıyor'da kalite rozeti: "FLAC 24/96", "Spotify 160 kbps".

**Bitti sayılır:**
- FLAC çalınıyor, Spotify ile karışık bir sıra çalışıyor.
- Yerel→yerel geçişler üst üste ve kesintisiz; Spotify→yerel geçişte üst üste binme yok.
- Tarama 10.000 dosyada 1 dakikanın altında; çalarken %3'ün altında CPU.

**Deneme sonucu (2026-11-29, `spikes/audio-engine`):** motor hazır, aşama ertelendi (kullanıcının yerel dosyası yok).
- FLAC/WAV/MP3/Ogg/Opus çözülüyor. Eşit güçlü çapraz geçiş kare doğruluğunda; duraklatma, ileri sarma, EQ açma/kapama tıklamasız.
- Ölçüm: çalarken tek çekirdeğin ~%1–1,4'ü, ~15 MB bellek; çal komutundan sese ~40 ms.
- Tasarım: kilitsiz tek ses geri çağrısı (`Mixer::render`), her kanala çözücü + yeniden örnekleyici iş parçacığı ve 2 sn halka arabellek.
- Yapılacaklar: boşluksuz birleşmeyi tek yeniden örnekleyiciye taşımak; EQ kapanınca ~6 dB ses farkını düzeltmek; Opus için CMake (CI dahil); özel mod (exclusive) `wasapi` crate'iyle ayrı iş.

### Aşama 3: YouTube katmanı (4–5 gün)

1. **Koşulları yeniden okumak** (YouTube API Services Terms ve Developer Policies) ve tasarımı buna göre kesinleştirmek: oynatıcının asgari boyutu, görünürlük, marka gösterimi, arka planda çalma.
2. **Oynatıcı:** Şimdi Çalıyor'da kapağın yerine YouTube IFrame oynatıcısı.
   - WebView2 (`wry` crate'i, pencerenin çocuğu olarak) içinde çalışır.
   - Mini oynatıcıda küçük video.
   - Kontrol ve olaylar JS köprüsüyle (oynat, duraklat, ileri sar, ses seviyesi, durum, konum).
3. **Arama:** YouTube Data API v3 `search.list`. Günlük kota yaklaşık 10.000 birim; bir arama 100 birim, yani günde yaklaşık 100 arama.
   - Sonuçlar önbelleğe alınır.
   - Tek aramada YouTube sonuçları ayrı bir bölüm olarak gösterilir.
4. **Kütüphane:** kullanıcının YouTube oynatma listeleri ve "Beğendiğim videolar" (OAuth, `youtube.readonly`). Bu listeler YouTube Music'te de görünüyor.
5. **Akıllı yedek:** Spotify'da çalınamayan şarkı için eşleştiriciyle YouTube'dan öneri. Kullanıcı açarsa otomatik geçiş.
6. Geçişler: YouTube oynatıcısının sesi JS ile kısılıp açılır. Spotify'la üst üste binmez; yerel dosyalarla biner.

**Bitti sayılır:**
- Spotify'da olmayan bir canlı kayıt YouTube'dan sıraya eklenip çalınıyor; oynatıcı görünür.
- Kaldırılmış bir Spotify şarkısı YouTube'dan otomatik bulunuyor.
- Kota aşılınca arama uyarı verip yalnızca yerel ve Spotify sonuçlarıyla devam ediyor.

**Deneme sonucu (2026-11-29, `spikes/youtube-embed`):** wry 0.58 + eframe 0.37 ile IFrame oynatıcı çalışıyor.
- Sayfa wry özel protokolüyle `https://mood.burqk1.app` kaynağından sunulur (`origin` playerVar). Satır içi HTML hata 153 verir.
- Köprü: `evaluate_script` ↔ `ipc.postMessage`. 3 sn yumuşak ses geçişi düzgün.
- Maliyet: WebView2 çalarken ~480 MB özel bellek, tek çekirdeğin ~%16'sı. Bu yüzden WebView yalnızca YouTube parçası çalarken oluşturulur, bitince kapatılır.
- Küçültme ya da tepsiye inme: duraklat + gizle (zorunlu).
- Mini oynatıcıdaki video en az 356×200 olmalı. Oynatıcının üstüne egui menüsü çizilemez.
- YouTube parçasına otomatik geçiş için oynatıcının görünür olması gerekir.

**Görünüm kararı (kullanıcı isteği):**
- Varsayılan "Kapak" görünümü: büyük alanda kapak durur. Kapak, Spotify eşleşmesinin kapağı ya da videonun küçük resmidir.
- Oynatıcı bu görünümde de bir köşede en küçük izinli boyutta (356×200) görünür kalır. Video gizlenip yalnızca ses çalınmaz; koşullar ses ve görüntünün ayrılmasını yasaklıyor.
- "Video" düğmesi oynatıcıyı büyütüp kapağın yerine koyar. Seçim ayarlarda saklanır.

**Kısıtlar:** YouTube Music'e özel öneri ve radyo API'si yok. YouTube sesini kayıpsız alamayız. Pencere kapalıyken ya da tepsideyken YouTube çalmaz; bu koşulların gereği, 1. adımda doğrulanacak.

### Aşama 4: Ev sunucuları (2–3 gün, isteğe bağlı)

- **Jellyfin:** kimlik doğrulama, kütüphane, `/Audio/{id}/universal` ile doğrudan FLAC akışı; AudioEngine ile çalar.
- **Navidrome ve Subsonic uyumlu sunucular:** Subsonic API (`stream.view`, `getAlbumList2`, `star`).
- Çevrimdışı önbellek: kendi sunucundan indirilen kendi dosyaların. Spotify ve YouTube için **yok**.

**Bitti sayılır:** sunucudaki bir albüm kayıpsız çalınıyor, sırada Spotify ve yerel dosyalarla karışık çalışıyor.

### Aşama 5: Birleşik deneyim (3–4 gün)

- **Tek arama:** tüm kaynaklar paralel, eşleştirici ile tekrarlar birleşir; her sonucun yanında kaynak ve kalite rozeti.
- **Birleşik karışımlar:** "Senin karışımın" tüm kaynaklardan seçer; DJ geçişleri kaynağa göre (üst üste ya da sırayla).
- **Kaynak tercih sırası:** aynı şarkı birden çok kaynaktaysa hangisi çalsın, örneğin "önce kayıpsız".
- **İstatistikler:** tüm kaynakları kapsar.
- **Ortak sıra paylaşımı:** Jam benzeri; yalnızca Mood kullanıcıları arasında, ileride.

### Aşama 6: Dağıtım (1–2 gün)

- Spotify katmanı **isteğe bağlı** olur: Spotify'ı kullanmayan biri Mood'u yalnızca yerel dosyalar, sunucu ve YouTube ile kullanabilir. Bu durumda geliştirici modu izin listesi gerekmez.
- Kurulum sihirbazı kaynak seçimiyle başlar: "Spotify kullanıyor musun?"
- README ve tanıtım: "premium, hafif, çok kaynaklı müzik çalar". Spotify'ın marka kurallarına uyulur; Mood bir "Spotify uygulaması" olarak sunulmaz.

## 5. Zaman çizelgesi (tahmini)

| Aşama | Süre | Kullanıcıya görünen sonuç |
|---|---|---|
| 0. Hazırlık | 0,5 gün | Ayarlarda "Kaynaklar" |
| 1. Çekirdek | 2–3 gün | Değişiklik yok (altyapı) |
| 2. Yerel + ses motoru | 4–6 gün | **Kayıpsız çalma, gerçek DJ geçişi, EQ** |
| 3. YouTube | 4–5 gün | Spotify'da olmayan şarkılar, akıllı yedek |
| 4. Sunucular | 2–3 gün | Jellyfin/Navidrome |
| 5. Birleşik deneyim | 3–4 gün | Tek arama, birleşik karışımlar |
| 6. Dağıtım | 1–2 gün | Spotify'sız da kurulabilen Mood |

**Güncel sıra:** 0 → 1 → 3 → 5 → 6; 2 ve 4 isteğe bağlı, sonra. (İlk taslakta 0 → 1 → 2 → 3 → 5 → 4 → 6 idi; kullanıcının yerel dosyası olmadığı ve önceliği Spotify ile YouTube'u birleştirmek olduğu için değişti.)

## 6. Riskler ve önlemler

| Risk | Etki | Önlem |
|---|---|---|
| YouTube koşulları beklenenden sıkı (örn. gömülü oynatıcı boyutu, kota) | 3. aşama daralır | Aşamanın ilk adımı koşulları okumak; gerekirse yalnızca "YouTube'da aç" bağlantısı |
| WebView2'nin egui/OpenGL penceresiyle birlikte çizimi | Titreme, odak sorunları | Ayrı çocuk pencere, yalnızca oynatıcı alanında; prototip ilk gün |
| Spotify grubunun ne zaman bittiğini yanlış algılamak | Sıra karışır, şarkı atlanır | Soloist olayları ve konum birlikte; zaman aşımı ve kayıt dosyası |
| Büyük yeniden düzenlemede hata | Bugünkü özellikler bozulur | Aşama 1 sonunda elle tam tur kontrol listesi |
| Spotify geliştirici kurallarının yine değişmesi | Bazı uç noktalar kapanır | Spotify katmanı izole; diğer katmanlar etkilenmez |
| Bellek ve CPU artışı (ses motoru, WebView2) | Performans hedefi | WebView2 yalnızca YouTube çalarken yüklenir; ses motoru boştayken kapalı |

## 7. Açık sorular

1. YouTube oynatıcısı Şimdi Çalıyor'da kapağın yerinde mi dursun, yoksa küçük bir köşe penceresinde mi?
2. Yerel müzik klasörlerin nerede, kaç şarkı var? (Tarama hızı ve dizin tasarımı için.)
3. Jellyfin veya Navidrome kullanıyor musun, ya da kurmak ister misin?
4. Özel mod (bit-perfect) açılınca diğer uygulamaların sesi o sırada kesilir. Bu bir seçenek olarak kalsın mı?
