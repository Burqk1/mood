# Mood: kontrol listesi

Her aşamanın sonunda ve her sürümden önce çalıştırılır. Yaklaşık 10 dakika sürer.

## Otomatik

- [ ] `cd app && cargo test --bin muzik`: tüm testler geçiyor
- [ ] `cargo build --release`: uyarılar dışında hata yok
- [ ] `powershell -File tools\perf.ps1 -Seconds 30` (müzik çalarken, Mood arka planda):

| Ölçüt | Hedef |
|---|---|
| Mood CPU (arka planda, çalarken) | < %1 tek çekirdek |
| Mood CPU (önde, görselleştirici kapalı) | < %5 tek çekirdek |
| Mood bellek, arka planda (working set) | < 40 MB |
| Mood bellek, önde | < 200 MB |
| Açılış (`-Exe` ile) | < 0,5 sn |

## Elle (Spotify)

- [ ] Açılış: ad, profil fotoğrafı, beğenilenler sayısı, çalma listeleri geliyor
- [ ] Beğenilenler'den bir şarkı açınca liste sırayla devam ediyor (karıştırma kapalı)
- [ ] Önceki/sonraki, ileri sarma, ses seviyesi, karıştır, tekrarla
- [ ] Beğen / beğeniden çıkar (satırda, çubukta, Şimdi Çalıyor'da)
- [ ] Sağ tık: sıraya ekle, listeye ekle, sanatçıya git, bağlantıyı kopyala
- [ ] Sanatçı adına tıklayınca sanatçı sayfası açılıyor
- [ ] Çalma listesi menüsü: ayrıntıları düzenle, sabitle, başka listeye ekle
- [ ] Şimdi Çalıyor: aç/kapa animasyonu, Sözler geçişi, Sıradakiler'e tıklama
- [ ] Mini oynatıcı: aç/kapa animasyonu, kontroller
- [ ] Cihaz menüsü: "Bu bilgisayar", ses çıkışı değiştirme
- [ ] Yumuşak geçiş: bir şarkının sonu kısılarak bitiyor, yenisi yükselerek başlıyor (`%APPDATA%\muzik\dj.log`)
- [ ] Tepsiye küçült, tepsiden göster, tepsi menüsünden çal/duraklat
- [ ] Ayarlar: tema rengi, renk profili, kapak renkleri
- [ ] Bildirimler cam görünümünde, menüler cam görünümünde

## Elle (her yeni kaynak eklendiğinde)

- [ ] Kaynağın kendi kütüphanesi ve araması
- [ ] Karışık sıra: Spotify → yeni kaynak → Spotify geçişleri
- [ ] Spotify içeren geçişlerde üst üste binme yok
- [ ] Kaynak kapatılınca uygulama sorunsuz çalışmaya devam ediyor
