# OpenDive Test 0.6.4-2

Bu sürüm Windows x64 için yayımlanmamış bir denemedir. Eski OpenDive'ı sistem tepsisinden tamamen kapatın. OpenDive Test'i başlatın ve balonun altında **TEST 0.6.4-2** yazdığını doğrulayın. Test ve ana sürümün ayarları ayrıdır.

## Onay ve odak kontrolü

- Otonom modda OpenDive, uygulama içindeki rutin bir görev için modelin önerdiği beklenmedik sistem komutunu çalıştırmaz. Bir kez ekran üzerinden yeni bir plan ister. Tek başına gelen ve hangi işlemi onaylayacağınızı belirtmeyen onay önerisini de yeniden planlar.
- Sistemde komut çalıştırma, hassas veri paylaşımı ve silme gibi riskli işlemlerde onay korunur. Onayın iletimi başarısız olursa aynı karttan tekrar deneyebilirsiniz. Bir onay başka bir işlem için kullanılamaz.
- Windows’ta onay kartı odağı almadan tıklanabilir. Girdi gönderilmeden önce asıl pencere ve işlem kimliği doğrulanır. Aynı pencerenin başlığı değişirse planlayıcı uygun olduğunda ekranı yeniden değerlendirir. Gerçekten başka bir pencereye geçerseniz girdi durur.
- “Projeler bağlantısına tıkla”, “Oluştur düğmesine tıkla” veya “Gelen Kutusu sekmesine geç” komutlarında OpenDive, işletim sisteminin sunduğu görünür denetimlerin türünü ve adını eşleştirir. Aynı adda iki eşleşme varsa seçim ister. Tarayıcı tüm denetimleri erişilebilirlik ağacına sunmayabilir.
- Windows’ta adı belirtilen bir arka plan penceresini sağa veya sola yerleştirme, taşıma, küçültme ve geri yükleme işlemleri odağı almadan yapılabilir. Arka planda serbest klavye ve fare kullanımı desteklenmez.
- Yerel öğrenme açıksa uygulama ve işlem türüne göre yanıt bekleme süresi ayarlanır. Tekrarlanan sessiz sonuçlarda süre en fazla 780 ms’ye çıkar. Hızlı yanıtlar süreyi yeniden düşürür. Ekran yakalama hataları yavaş yanıt olarak kaydedilmez.

## Bir işlem ne zaman tamamlanmış sayılır?

- OpenDive bir düğmeye tıklamadan önce etkin pencereyi ve denetimi yeniden okur. Düğme yer değiştirmişse aynı pencerede aynı ad ve rolde tek eşleşme arar ve kısa bir beklemenin ardından tekrar kontrol eder. Önceki bir onayı yeni hedefe taşımaz.
- Bir tıklamadan sonra hedefin yakınındaki değişikliği veya ekranın birden fazla bölgesindeki tepkiyi ölçer. Tek başına uzaktaki bir animasyon yeterli değildir. Tepki doğrulanmazsa planlayıcı aynı hedefe koordinatla dönemez. Aynı pencerede farklı bir düğme önerebilir. Bu belirsiz alternatif kullanıcı incelemesine gider. Yazma ve gönderme adımları sessiz kalırsa bunları yeniden göndermez.
- Basit bir kaydırma sonuç vermezse aynı belge ve odağın korunduğu doğrulandığında bir kez Page Up veya Page Down denenebilir. Yerel öğrenme açıksa iki olumlu tepki sonrasında uygulama ve yön için bu yöntem öncelik kazanır. Belirsiz sonuç tercihi devre dışı bırakır. Bu istatistikler bir model eğitmez.
- Canva ve CapCut için Windows, yerel kurulum yollarını ve Başlat menüsündeki uygun kısayolları denetler. Kısayolun komut argümanlarını yürütmez. Windows'un uygulama kayıtları da kullanılır. Başlatma isteği kabul edildiğinde aynı komut ikinci kez gönderilmez.

## Tasarım ve model seçimi

1. Otonom modda “Yılbaşı için post hazırla” deyin. Özel talimat yoksa önce amaç, kitle ve mesaj sorulur. Sonraki yanıtı beş dakika içinde “Detaylar” ile başlatın. Örneğin “Detaylar, kahvemin müşterileri için Instagram'da paylaşılacak sıcak bir teşekkür. Kampanya yok.”
2. Yazı içeren bir tasarımda arama, şablon seçimi ve düzenleme ayrı adımlardır. Tamamlandığı söylendiğinde uygulama aynı görsel modele önceki konuşmayı ve beklenen metni vermeden son ekranı tekrar okutur. Düzenleyici, okunabilirlik, yer tutucular ve son yazılan metin kontrol edilir. Bu ek çağrı zaman ve sağlayıcı ücreti gerektirebilir. Sonuç taslakla sınırlıdır. Kaydetme veya paylaşma doğrulanmış sayılmaz.
3. Bu kontrol Türkçe ve İngilizce belirli tasarım isteklerinde çalışır. Görsel okuma hataları, değişen belge başlıkları, şekilden oluşan tasarımlar ve altı karakterden kısa yazılar doğrulamayı engelleyebilir. Araştırma gerektiğinde planlayıcıya kaynak kontrolü talimatı verilir. Her görevde araştırma yapıldığını garanti eden bir mekanizma yoktur.
4. Ayarlar → Gemini → **API’den modelleri getir** kayıtlı anahtarla Google'ın model listesini sorgular. Seçim kendiliğinden değişmez. Ekran girdisi desteği ve kota bu listeden doğrulanamaz. Dengeli mod karmaşık işlerde modele düşünme bütçesi tanıyabilir.

## İncelenen kaynaklar

Aşağıdaki liste incelenen bileşenleri ve OpenDive için kararları gösterir. Cua'dan uyarlanan Windows kodunun bildirimi APP-LICENSES.txt dosyasındadır. Diğer projeler bu pakette bağımlılık olarak kurulmaz.

| Kaynak | OpenDive için karar |
|---|---|
| [Cua](https://github.com/trycua/cua/tree/65c84a97cd/libs/cua-driver/rust) ve [Qwen](https://github.com/QwenLM/open-computer-use/tree/7c821a1c7f/packages/cua-driver) | Windows uygulama bulma, hedefi tekrar doğrulama ve süreli bekleme. Genel arka plan girdisi henüz yok. |
| [OpenAI CUA](https://github.com/openai/openai-cua-sample-app/blob/6dd34b40ac/python-app/app/responses_loop.py), [UI-TARS](https://github.com/bytedance/UI-TARS-desktop/tree/3ac2cb8d94), [Agent-S](https://github.com/simular-ai/Agent-S/tree/0e6270afcc), [UFO](https://github.com/microsoft/UFO/tree/eae3c0a8d1) | Tekrarlı işlemden kaçınma, adım sonucu ve hedefe geri dönme. OpenDive kendi planlayıcısını kullanıyor. |
| [Freefall](https://github.com/walidboulanouar/freefall/blob/4367cb87f6/app/Sources/FreefallClient/FrameGate.swift), [Terminator](https://github.com/mediar-ai/terminator/blob/73a381c0c1/crates/terminator/src/element.rs), [Playwright](https://github.com/microsoft/playwright/blob/bc164873ac/packages/playwright-core/src/server/dom.ts) | Küçük ekran değişikliklerini algılama ve işlemden önce denetim kararlılığı. |
| [Playwright MCP](https://github.com/microsoft/playwright-mcp/tree/5b6f4fc2ab), [DevTools MCP](https://github.com/ChromeDevTools/chrome-devtools-mcp/blob/57eb74e3c9/src/TextSnapshot.ts), [browser-use](https://github.com/browser-use/browser-use/blob/b9e14693e6/browser_use/agent/loop.py) | Sonraki adım olarak sekmeye bağlı ve sayfa değişiminde geçersizleşen öğe kimlikleri. Genel uzaktan hata ayıklama bağlantısı açılmadı. DevTools MCP BSD-3-Clause kullanıyor. |
| [Rust MCP SDK](https://github.com/modelcontextprotocol/rust-sdk/blob/64dcfe7ca0/LICENSE), [Munim](https://github.com/munimtechnologies/munim-computer-use/tree/a41b6d2d5c) | Mevcut yerel Rust MCP sunucusu korunuyor. SDK'da MIT ve Apache-2.0 geçiş koşulları bulunuyor. |
| [OmniParser](https://github.com/microsoft/OmniParser/tree/a25511420c) | Mevcut numaralı erişilebilirlik denetimleri korunuyor. Depodaki LICENSE, README rozeti ve farklı ağırlıkların koşulları aynı değil. Ağırlıklar dağıtılmıyor. |
| [Wisper](https://github.com/hudsonbrendon/wisper/blob/f5d6777d8d/src-tauri/Cargo.toml), [Murmur](https://github.com/kurenn/murmur/blob/5c1eac21da/src-tauri/Cargo.toml), [whisper.cpp](https://github.com/ggml-org/whisper.cpp/tree/c331e9ca30), [Silero VAD](https://github.com/snakers4/silero-vad/tree/446da2ad95) | Yerel ses işleme ve imzalı güncelleme ayrı çalışma gerektiriyor. Bu kurucu imzasız. |
