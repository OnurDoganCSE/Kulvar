# Kulvar

Discord için yerel bağlantı düzenleyici: Türkiye'deki DPI engeline rağmen Discord'un açılmasını sağlar. Çekirdek sürücüsü yüklemez, başka programların içine girmez ve yönetici izni istemez.

## İndir

**[Kulvar'ı indir (Windows 10 / 11)](https://github.com/OnurDoganCSE/Kulvar/releases/latest/download/Kulvar-setup.exe)** · [İndirme sayfası](https://onurdogancse.github.io/Kulvar/) · [Tüm sürümler](https://github.com/OnurDoganCSE/Kulvar/releases)

Kurulum dosyasını çalıştır; Kulvar ilk açılışta hattın için en uygun yöntemi kendisi bulur ve Discord'u korumalı olarak açar. Windows "bilgisayarınızı korudu" uyarısı verirse **Ek bilgi → Yine de çalıştır**. Kulvar yeni sürümleri kendisi bulur ve günceller.

## Nasıl çalışır

1. Bilgisayarında yalnızca `127.0.0.1` adresini dinleyen bir SOCKS5 / HTTP CONNECT proxy açar.
2. Discord'u `--proxy-server` bayrağıyla bu proxy üzerinden başlatır. Discord'un dosyalarına dokunmaz.
3. Discord alan adlarını DNS-over-HTTPS (Cloudflare / Google, IP üzerinden) ile çözer.
4. Discord bağlantılarının ilk TLS paketini (ClientHello), DPI'ın site adını (SNI) okuyamayacağı şekilde böler.
5. Diğer tüm trafik proxy'den dokunulmadan geçer.

**Otomatik tarama**, 9 stratejinin her birini ayrı bir geçici proxy üzerinden gerçek Discord uç noktalarına karşı test eder (4 hedef × 3 tur). Bunlardan en hafif çalışanı seçer, sonucu kaydeder ve bağlantı koparsa sıradakine geçer.

## Neden 2. bayttan bölme?

ClientHello'nun yalnızca ilk baytı (`0x16`) ayrı gönderilirse DPI bağlantıyı tanımaya devam ediyor. TLS 1.3 geçiyor ama TLS 1.2 bağlantıları birkaç paket sonra kesiliyor. Discord'un güncelleyicisi TLS 1.2 kullandığı için bu durumda "Checking for updates" ekranında takılıyor. Bölme 2. bayttan yapılınca (GoodbyeDPI `-e 2` ile aynı) iki sürüm de sorunsuz geçiyor. Otomatik tarama bu yüzden her stratejiyi TLS 1.2 ile de test ediyor.

Güvenlik ağı olarak iki önlem daha var:
- Discord'a giden TLS 1.2 bağlantıları sunucudan 6 saniye yanıt alamazsa kapatılır.
- "Güncelleme takılırsa yine de aç" ayarı, Discord'un kendi `settings.json` dosyasına `DESKTOP_TTI_UPDATE_CHECK_DEADLINE_MS = 8000` yazar (yedek alınır, Ayarlar'dan kapatılabilir).

## Geliştirme

```sh
npm install
npm run tauri dev                         # uygulamayı geliştirme modunda açar
cd src-tauri && cargo test                # birim testleri
cd src-tauri && cargo run --bin probe     # arayüzsüz canlı tarama
cd src-tauri && cargo run --bin tlstest   # her stratejiyi updates.discord.com'a TLS 1.2 ve 1.3 ile dene
npm run tauri build                       # NSIS kurulum dosyası (kullanıcı başına, yönetici izni yok)
```

## Kod yapısı

```
src-tauri/src/
  engine/mod.rs     proxy dinleyicisi, SOCKS5/CONNECT, aktarma, istatistikler
  engine/desync.rs  stratejiler ve ClientHello bölme planı
  engine/tls.rs     ClientHello / SNI ayrıştırma
  engine/dns.rs     DoH çözümleyici + önbellek
  probe.rs          otomatik strateji tarayıcı ve sağlık kontrolü
  discord.rs        Discord kurulumunu bulma / başlatma
  config.rs         ayarlar, Windows ile başlatma (HKCU Run)
  lib.rs            Tauri komutları, tepsi, otomatik yedek strateji
src/                arayüz (HTML/CSS/TS)
```

> Kulvar bağımsız bir projedir; Discord Inc. ile bağlantılı değildir. (Eski adı: discordns)
