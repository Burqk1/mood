<p align="center"><img src="docs/logo.png" width="140" alt="Mood"></p>

<h1 align="center">Mood</h1>

<p align="center">
  Windows için hafif, cam görünümlü bir Spotify + YouTube müzik istemcisi.<br>
  Rust ile yazıldı · resmi Spotify bileşenleriyle çalar · 10 MB kurulum
</p>

<p align="center">
  <a href="../../releases/latest"><b>⬇ Mood-Setup.exe'yi indir</b></a> ·
  <a href="#kurulum">Kurulum</a> ·
  <a href="#özellikler">Özellikler</a> ·
  <a href="#sık-sorulanlar">SSS</a>
</p>

<p align="center"><img src="docs/screenshots/home.jpg" width="900" alt="Ana sayfa"></p>

---

## Neden?

Resmi Spotify masaüstü uygulaması bir web tarayıcısının üstünde çalışır ve boşta bile 1 GB'tan fazla bellek kullanır. **Mood** aynı hesabı, aynı kütüphaneyi ve aynı şarkıları; yerel olarak çizilen, Apple'ın Liquid Glass tasarım dilinden ilham alan bir arayüzle sunar. Spotify'da olmayan şarkılar için YouTube'u da aynı sıraya, aynı listelere ekler.

| | **Mood** (çalarken) | Spotify masaüstü (boşta) |
|---|---|---|
| Açılış | **0,13 sn** | 0,88 sn |
| Bellek (Görev Yöneticisi) | **~17 MB** | ~1.060 MB |
| İşlemci (Görev Yöneticisi, toplam) | **%0,1–0,6** | ~%1 |
| Kurulum boyutu | **10 MB** (+31 MB Soloist) | 444 MB |

<sub>Aynı bilgisayarda (8 çekirdek) ölçüldü; Mood müzik çalarken, Spotify boşta beklerken. Açılışta ve Mood'u aktif kullanırken bellek geçici olarak yükselir (en fazla ~130 MB). Bunun çoğu ekran kartı sürücüsünün tek seferlik yüküdür; Mood'un kendi kodu ~8 MB. Mood odakta olmadığında kullanılmayan belleği birkaç saniye içinde Windows'a geri verir. Bir YouTube videosu oynarken Windows'un video bileşeni (WebView2) ~360 MB daha kullanır; video kapanınca bu bellek geri verilir. "Mümkünse Spotify'dan çal" ayarı açıkken Spotify'da bulunan şarkılarda video hiç açılmaz.</sub>

## Ekran görüntüleri

<table>
  <tr>
    <td><img src="docs/screenshots/now-playing.jpg" alt="Şimdi çalıyor"></td>
    <td><img src="docs/screenshots/liked.jpg" alt="Beğenilen şarkılar"></td>
  </tr>
  <tr>
    <td align="center"><b>Şimdi Çalıyor</b>: albüm rengini alan arka plan, sıradakiler, senkron sözler</td>
    <td align="center"><b>Beğenilenler</b>: eklenme tarihi, ruh hali filtreleri, sürükle-bırak sıralama</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/stats.jpg" alt="İstatistikler"></td>
    <td><img src="docs/screenshots/settings.jpg" alt="Ayarlar"></td>
  </tr>
  <tr>
    <td align="center"><b>İstatistikler</b>: kendi “Wrapped”in, bilgisayarında tutulur</td>
    <td align="center"><b>Ayarlar</b>: tema rengi, yumuşak geçiş, ses dengeleme, ses çıkışı</td>
  </tr>
  <tr>
    <td><img src="docs/screenshots/library.jpg" alt="Kütüphane"></td>
    <td align="center"><img src="docs/screenshots/mini.jpg" width="260" alt="Mini oynatıcı"><br><b>Mini oynatıcı</b>: her zaman üstte</td>
  </tr>
  <tr>
    <td align="center"><b>Kütüphane</b>: çalma listeleri, albümler, sanatçılar, podcast'ler</td>
    <td></td>
  </tr>
</table>

## Özellikler

### Dinleme
- Beğenilenler, çalma listeleri, albümler, sanatçılar, podcast'ler ve arama
- Beğen, kaydet, takip et; çalma listesi oluştur, adlandır, açıklama ekle, gizle veya herkese aç, sil
- Şarkıları listeye ekle veya çıkar, listeleri birbirine kopyala, listeleri kenar çubuğunda sabitle
- Kendi listelerinde ve Beğenilenler'de sürükle-bırak sıralama (Beğenilenler'deki sıra yalnızca bu uygulamada geçerli)
- Tablolarda arama, sütunlara göre sıralama; kullanılamayan şarkılar Spotify'daki gibi gri görünür
- Sıradakiler: kapaklarıyla listelenir, tıklayınca o şarkıya geçilir
- **Senkron şarkı sözleri** (LRCLIB): yan panelde veya tam ekran; satıra tıklayınca şarkı o ana atlar

### Akıllı çalma
- **Yumuşak geçiş:** şarkının sonu ayarlanabilir sürede (1–12 sn) kısılır, sondaki boşluk beklenmeden yeni şarkı alçaktan yükselerek başlar
- **Ses dengeleme:** şarkılar arasındaki ses farkı otomatik eşitlenir
- **Tempo ve enerji öğrenme:** dinlediğin şarkılar ölçülür; karışımlar buna göre akıcı sıralanır
- **Senin için karışımlar:** Senin karışımın, Sakin, Enerjik, Odak ve Keşfet; dinleme geçmişinden kurulur
- **Tür karışımları:** "Bu şarkıya benzer", "Arabesk karışımı" gibi; kendi Last.fm anahtarınla daha isabetli
- **Sanatçı karışımı** (Spotify radyosunun yerine) ve **sonsuz çalma**: tek bir şarkı açtığında sıra benzer, yeni şarkılarla devam eder
- **Akıllı listeler:** Son 30 günün favorileri, Beğenip hiç dinlemediklerin, Unuttukların, Tekrar tekrar; tek tıkla Spotify listesi olarak kaydedilebilir
- **Yeni çıkanlar:** takip ettiğin ve en çok dinlediğin sanatçıların son 30 gündeki albüm ve teklileri, görmediklerinde "Yeni" işaretiyle
- **Spotify'ın önerileri:** Haftalık Keşif veya Daily Mix'in paylaşım linkini yapıştır, ana sayfaya sabitlensin
- Uyku zamanlayıcısı (15/30/45/60 dk veya şarkı bitince)

### YouTube
- Spotify'da olmayan şarkıları YouTube'dan bul ve çal: arama sonuçlarında Spotify şarkılarının altında, ya da bir YouTube linkini arama kutusuna yapıştırarak
- Resmi YouTube oynatıcısıyla, Şimdi Çalıyor'da kapağın yerinde; ekranı küçültünce köşede küçük pencerede devam eder
- **Mümkünse Spotify'dan çal:** video Spotify'da da varsa oradan çalar, istersen "Videoyu aç" ile videoya geçersin
- Spotify ve YouTube şarkıları aynı sırada, karıştır/tekrarla ile birlikte çalışır; YouTube dinlemeleri son dinlenenlerde ve istatistiklerde görünür
- **Mood listeleri ve beğenileri:** Spotify şarkılarıyla YouTube videolarını aynı listede tut
- Kendi ücretsiz YouTube Data API anahtarınla çalışır (Ayarlar → Kaynaklar)

### Görünüm
- GPU shader'ı ile çizilen **Liquid Glass**: cam çalma çubuğu, menüler, pencereler ve bildirimler
- Albüm kapağının rengini alan arka plan, ya da sabitleyebileceğin ve profil olarak kaydedebileceğin bir tema rengi
- Serif başlıklar, nokta-matris seviye göstergesi, gerçek spektrum görselleştirici
- Animasyonlu geçişler: kapak çubuktan büyüyerek açılır, başlıklar kaydırınca küçülür
- Komut paleti (**Ctrl+K**), mini oynatıcı, çerçevesiz pencere

### Windows ile uyum
- Klavyedeki medya tuşları ve Windows ses panelinde şarkı ile kapak
- Sistem tepsisi: kapatınca tepside çalmaya devam eder, Windows ile başlayabilir
- Ses çıkışı seçimi (ör. kulaklık veya DAC) ve **kayıpsız ses seviyesi** modu (Soloist %100, ses Windows'tan ayarlanır)
- Discord'da “Dinliyor” durumu, Last.fm scrobble
- **Jam:** telefonundan başlattığın Jam'in ortak sırası burada görünür, buradan şarkı eklenebilir

### Profil ve istatistik
- Profil: bu ayın en çok dinlenen sanatçıları ve şarkıları, çalma listelerin
- İstatistikler: toplam süre, en çok dinlenenler, saat ve gün dağılımı, en uzun seri (bilgisayarında tutulur)

## Kurulum

1. [Releases](../../releases/latest) sayfasından **Mood-Setup.exe**'yi indir ve çalıştır.
   - Yönetici izni istemez. Program `%LOCALAPPDATA%\Programs\Mood` klasörüne kurulur; Başlat menüsüne ve masaüstüne kısayol eklenir, Windows'un *Uygulamalar* listesinden kaldırılabilir.
   - Windows SmartScreen “tanınmayan uygulama” diyebilir: **Ek bilgi → Yine de çalıştır**. Dosya imzalı değil; kaynak kodu bu depoda, kurulum dosyası GitHub Actions'ta derleniyor (her sürümün yanında SHA-256 özeti var).
2. İlk açılışta **Kurulum** sayfası seni adım adım götürür:
   1. **Soloist:** Spotify'ın indirme sayfası açılır. Windows x86_64 zip dosyasını indir; Mood indirme bitince onu kendisi kurar.
   2. **API anahtarı:** [Spotify Developer](https://developer.spotify.com/dashboard) sitesinde Soloist bölümünden kendi anahtarını (`spak_…`) oluştur ve kopyala. Mood panodan kendisi alır.
   3. **Bu bilgisayarı seç:** telefonundaki Spotify'da cihazlar listesinden bilgisayarını seç (ör. “Ahmet PC”). Bir kez yeterli.
   4. **Spotify ile bağlan:** kütüphanen için tarayıcıda giriş yap.
3. İsteğe bağlı, **Ayarlar → Kaynaklar**:
   - **YouTube:** [Google Cloud Console](https://console.cloud.google.com/apis/library/youtube.googleapis.com)'da YouTube Data API v3'ü etkinleştir, bir API anahtarı oluştur (yalnızca bu API ile sınırlaman önerilir) ve kopyala; Mood panodan kendisi alır. Ücretsizdir; günlük kota yaklaşık 100 aramaya yeter, aramalar 7 gün önbellekte tutulur.
   - **Last.fm:** tür karışımları için [Last.fm API](https://www.last.fm/api/account/create) anahtarını yapıştır.

### Gereksinimler
- Windows 10/11 (64-bit), OpenGL 3.3 destekleyen bir ekran kartı
- **Spotify Premium**
- YouTube için **Microsoft Edge WebView2** (Windows 11'de ve güncel Windows 10'da hazır gelir; yoksa kurulum seni indirme sayfasına yönlendirir)
- Uygulama Spotify'ın geliştirici modunda: giriş yapabilmek için depo sahibinin seni izinli kullanıcılara eklemesi gerekir. Alternatif olarak Kurulum sayfasından kendi Client ID'ni girebilirsin (kendi Spotify uygulamanda Redirect URI: `http://127.0.0.1:8898/callback`).

## Kısayollar

| Tuş | İşlev |
|---|---|
| **Boşluk** | Çal / duraklat |
| **Ctrl + →  /  Ctrl + ←** | Sonraki / önceki şarkı |
| **Ctrl + K** | Komut paleti (her yerde ara, git, çal) |
| **Alt + Shift + B** | Çalan şarkıyı beğen / beğeniden çıkar |
| **Esc**  /  **Alt + ←** | Geri |
| **Orta tuş** | Otomatik kaydırma (Windows'taki gibi) |
| **Medya tuşları** | Çal/duraklat, sonraki, önceki |

## Nasıl çalışıyor?

```
┌──────────────────── Mood (Rust, egui + OpenGL) ────────────────────┐
│ arayüz · Liquid Glass shader · ortak sıra (router) · DJ · istatistik │
└──────┬──────────────────┬───────────────────┬──────────────────────┘
       │ yerel WebSocket  │ HTTPS (OAuth PKCE)│ WebView2 + HTTPS
┌──────▼──────────┐ ┌─────▼────────────┐ ┌────▼──────────────────────┐
│ Spotify Soloist │ │ Spotify Web API  │ │ YouTube IFrame oynatıcısı │
│ (resmi, sesi    │ │ kütüphane, arama,│ │ + YouTube Data API        │
│  çalan bileşen) │ │ listeler         │ │ (arama, video bilgisi)    │
└─────────────────┘ └──────────────────┘ └───────────────────────────┘
```

- **Ses** Spotify'ın resmi, başsız istemcisi **Soloist** ile çalar; kopya korumasına dokunulmaz, hiçbir şarkı kaydedilmez veya indirilmez.
- **Kütüphane** senin Spotify hesabınla, Spotify Web API üzerinden gelir.
- **YouTube** yalnızca resmi gömülü oynatıcıyla, görünür bir video olarak çalar; ses ayıklama, indirme veya reklam engelleme yok.
- **Görselleştirici ve DJ motoru** yalnızca Windows'un ses çıkışını *ölçer* (seviye ve spektrum); sese müdahale etmez.

## Sınırlar

Bunlar Spotify'ın Soloist'e ve geliştirici moduna koyduğu sınırlar; uygulamada aşılamaz:

- **Ses kalitesi 160 kbps** (Ogg Vorbis). Soloist'te kalite seçeneği yok.
- **Gerçek çapraz geçiş** (iki şarkı üst üste) mümkün değil: bir hesapta aynı anda tek ses akışı çalabiliyor. Mood bunun yerine yumuşak kısma ve yükselerek açılma kullanır.
- **Takipçi listesi, başka kullanıcıların profilleri, sanatçı takipçi sayısı, Spotify radyosu ve öneriler** geliştirici modundaki uygulamalara kapalı. Haftalık Keşif gibi Spotify'ın hazırladığı listelerin içi okunamıyor; Mood bunları linkle çalar ve çalarken gelen sırayı hatırlar.
- **YouTube yalnızca görünür videoyla çalar:** YouTube'un kuralları gereği sadece ses, arka planda veya pencere tepsideyken çalma yok. Video en az 356×200 boyutunda görünür kalır.
- Çevrimdışı indirme yok.

## Sık sorulanlar

**Hesabım için güvenli mi?**
Giriş, Spotify'ın kendi sayfasında yapılır (OAuth PKCE); şifren uygulamaya hiç girmez. Oturum bilgileri yalnızca senin bilgisayarında (`%APPDATA%\muzik`) tutulur. Spotify dışında veri yalnızca senin kullandığın özelliklerle gider: şarkı sözleri için çalan şarkının adı LRCLIB'e; açarsan Discord'a ve Last.fm'e; YouTube açıksa arama sözcüklerin YouTube'a (kendi API anahtarınla). API anahtarların yalnızca bilgisayarında saklanır. Reklam, telemetri veya istatistik toplama yok.

**Spotify kapalıyken çalışır mı?**
Evet. Spotify uygulamasının açık olmasına gerek yok; Soloist kendi başına çalar.

**Telefondan kontrol edebilir miyim?**
Evet. Bilgisayarın Spotify Connect cihazı olarak görünür; telefondan şarkı değiştirebilir, ses açıp kısabilirsin.

**Soloist neden ayrıca indiriliyor?**
Soloist'in kullanım koşulları onu başka bir programla birlikte dağıtmaya izin vermiyor. Mood, indirdiğin zip'i kendisi kurar. Soloist sürümleri 90 günde bir sona eriyor; süre dolmadan uygulama uyarır.

## Kaynaktan derleme

```bat
build-release.cmd        :: → dist\Mood-Setup.exe
```

Rust (stable, MSVC) gerekir. GitHub'da `v*` etiketi atıldığında Actions aynı kurulum dosyasını derleyip Releases'e ekler.

---

<sub>Mood bağımsız bir projedir; Spotify AB ile bir bağlantısı yoktur. Spotify, Spotify AB'nin ticari markasıdır. Uygulama yalnızca Spotify'ın resmi bileşenlerini ve herkese açık API'lerini kullanır.</sub>
