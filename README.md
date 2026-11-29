<p align="center"><img src="docs/logo.png" width="160" alt="Müzik"></p>

# Müzik

Windows için hafif, cam görünümlü bir Spotify istemcisi. Ses, Spotify'ın resmi **Soloist** bileşeniyle çalar; kütüphane, arama ve çalma listeleri Spotify Web API'den gelir.

Resmi Spotify uygulamasına göre yaklaşık 5 kat az RAM kullanır ve 7 kat hızlı açılır (ölçümler aşağıda).

## Kurulum

1. [Releases](../../releases/latest) sayfasından **Muzik-Setup.exe** dosyasını indir ve çalıştır. Yönetici izni istemez; program `%LOCALAPPDATA%\Programs\Muzik` klasörüne kurulur, Başlat menüsüne ve masaüstüne kısayol eklenir.
   - Windows SmartScreen "tanınmayan uygulama" uyarısı verebilir: **Ek bilgi → Yine de çalıştır**. Dosya imzalı değil; kaynak kodu bu depoda ve kurulum dosyası GitHub Actions'ta derleniyor.
2. İlk açılışta **Kurulum** sayfası seni adım adım götürür:
   1. **Soloist**: Spotify'ın indirme sayfası açılır, Windows x86_64 zip dosyasını indir ve **İndirilenlerden kur**'a bas. (Soloist'in lisansı onu başka bir programın içinde dağıtmaya izin vermediği için bu adım gerekli.)
   2. **Soloist API anahtarı**: [Spotify Developer](https://developer.spotify.com/dashboard) sitesinde Soloist bölümünden kendi anahtarını oluştur (`spak_…`) ve yapıştır.
   3. **Bu bilgisayarı seç**: telefonundaki Spotify'da cihazlar listesinden bilgisayarını seç (ör. “Ahmet PC”).
   4. **Spotify ile bağlan**: kütüphanen için giriş yap.

### Gereksinimler

- Windows 10/11 (64-bit), OpenGL 3.3 destekli ekran kartı
- **Spotify Premium**
- Uygulama Spotify'ın geliştirici modunda: giriş yapabilmen için depo sahibinin seni izinli kullanıcılara eklemesi gerekir. İstersen Kurulum sayfasından kendi Client ID'ni girebilirsin (kendi Spotify uygulamanda Redirect URI: `http://127.0.0.1:8898/callback`).

## Özellikler

- Beğenilenler, çalma listeleri, albümler, sanatçılar, arama; beğen / kaydet / takip et
- Çalma listesi oluşturma, adlandırma, silme; şarkı ekleme/çıkarma; sıralama ve filtre
- Senkron şarkı sözleri (LRCLIB), Jam ile birlikte dinleme, cihaz seçici
- Uyku zamanlayıcısı, Windows medya tuşları ve ses paneli, Discord “Dinliyor” durumu
- Komut paleti (Ctrl+K), mini oynatıcı, Liquid Glass shader
- Gerçek görselleştirici (Windows ses çıkışından spektrum), ses çıkışı seçici, kayıpsız ses seviyesi modu (Soloist %100)
- Yumuşak geçiş, sanatçı karışımı, tam ekran şarkı sözleri, listede sürükle-bırak sıralama
- Podcast'ler, dinleme istatistikleri, Last.fm scrobble, sistem tepsisi ve Windows ile başlatma
- Akıllı geçiş (sondaki sessizliği atlar), ses dengeleme, tempo/enerji öğrenme
- Senin için karışımlar (Senin karışımın, Sakin, Enerjik, Odak, Keşfet) ve sonsuz çalma
- Cam menüler, tema rengi sabitleme ve renk profilleri, Ayarlar sayfası, kullanılamayan şarkıları gri gösterme

## Performans (aynı bilgisayar)

| | Müzik (çalarken) | Spotify masaüstü (boşta) |
|---|---|---|
| Açılış | 0,13 sn | 0,88 sn |
| RAM | ~200 MB | ~1.060 MB |
| CPU (30 sn ort.) | %6,5 tek çekirdek | %7,7 tek çekirdek |
| Kurulum boyutu | 8 MB + 31 MB Soloist | 444 MB |

## Kaynaktan derleme

```
build-release.cmd        → dist\Muzik-Setup.exe
```

Rust (stable, MSVC) gerekir. GitHub'da `v*` etiketi atıldığında Actions aynı kurulum dosyasını derleyip Release'e ekler.

## Notlar

- Ses kalitesi Soloist'in sınırında: şu an 160 kbps Ogg Vorbis. Spotify Soloist'e kalite seçeneği ekleyene kadar artırılamaz.
- Hiçbir şarkı indirilmez veya kaydedilmez; DRM'e dokunulmaz.
