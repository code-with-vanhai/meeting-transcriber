# Meeting Transcriber

**Chép lời cuộc họp ngay trên máy Windows của bạn: tiếng Việt hoặc tiếng Anh, không cần mạng, không gửi âm thanh đi đâu.**

[English](README.md) · **Tiếng Việt**

> [!NOTE]
> **Bản thử nghiệm.** Chưa có bản tải sẵn, bạn cần [tự build app](#dành-cho-người-phát-triển). App chưa có chữ ký số nên Windows SmartScreen có thể cảnh báo khi mở lần đầu.

<table>
  <tr>
    <td align="center" width="50%"><img src="docs/images/live.png" alt="Cửa sổ đang chép lời: lời của tôi ở bên phải, âm thanh máy ở bên trái" width="340"></td>
    <td align="center" width="50%"><img src="docs/images/saved.png" alt="Phiên đã dừng, app báo tên tệp ghi âm vừa lưu" width="340"></td>
  </tr>
  <tr>
    <td align="center"><b>Đang chép:</b> lời bạn bên phải, tiếng máy bên trái</td>
    <td align="center"><b>Đã dừng:</b> sao chép, xuất TXT/SRT, tệp ghi âm đã lưu</td>
  </tr>
</table>

<p align="center">
  <img src="docs/images/subtitles.png" alt="Cửa sổ phụ đề tách rời" width="620"><br>
  <b>Phụ đề tách rời:</b> đặt cạnh cửa sổ họp, có thể ghim luôn trên cùng
</p>

## Làm được gì

| | Tính năng | Chi tiết |
| --- | --- | --- |
| 💬 | **Chép lời trực tiếp** | Chép mọi âm thanh phát ra loa hoặc tai nghe bạn chọn, hiện dạng khung chat có mốc thời gian |
| 🎙️ | **Ghi âm tùy chọn** | Một ô đánh dấu; tiếng máy và mic của bạn nằm chung một tệp `.m4a` |
| 🔇 | **Theo nút mic của Teams** | Bạn tắt mic trong Teams thì app cũng không ghi, không chép giọng bạn |
| 🪟 | **Phụ đề tách rời** | Cửa sổ nhỏ hiện câu đang nói, phóng to thu nhỏ được chữ |
| 📄 | **Chép từ tệp có sẵn** | Mở hoặc kéo thả tệp WAV, MP4 |
| ⬇️ | **Xuất kết quả** | Sao chép, `TXT` hoặc phụ đề `SRT` |

## Bắt đầu nhanh

Đã chạy thử trên Windows 11.

**1. Chuẩn bị thư mục.** Đặt ba tệp nhận dạng giọng nói vào thư mục `models` cạnh app (xem [cách tải](#tải-bộ-nhận-dạng-giọng-nói)):

```text
MeetingTranscriber/
├── MeetingTranscriber-Desktop.exe
└── models/
    ├── vi.tzf            tiếng Việt
    ├── en-ru-uk.tzf      tiếng Anh
    └── silero_vad.onnx   luôn cần
```

**2. Vào cuộc họp trước**, rồi mở `MeetingTranscriber-Desktop.exe`.

**3. Ở tab Trực tiếp**, chọn loa hoặc tai nghe đang nghe họp và chọn ngôn ngữ.

**4. Cần ghi âm?** Đánh dấu **Lưu bản ghi âm**. App sẽ nhớ lựa chọn này.

**5. Bấm Bắt đầu.** Xong thì bấm **Dừng**, rồi sao chép hoặc xuất bản chép.

> [!TIP]
> Nên đeo tai nghe. App chưa có khử vọng, nên khi dùng loa ngoài, mic có thể thu lại tiếng người khác và lời bị chép hai lần.

> [!IMPORTANT]
> Hãy báo cho mọi người trong cuộc họp trước khi ghi âm hoặc chép lời.

## Mic hoạt động thế nào

App chỉ mở mic khi ô **Lưu bản ghi âm** được đánh dấu.

| Tình huống | Giọng bạn | Tiếng máy |
| --- | --- | --- |
| Không đánh dấu ghi âm | Không mở mic | Chỉ chép lời |
| Đang họp Teams, mic **bật** | ✅ Ghi và chép | ✅ Ghi và chép |
| Đang họp Teams, mic **tắt** | ❌ Không | ✅ Ghi và chép |
| Không đọc được trạng thái mic của Teams | ❌ Không | ✅ Ghi và chép |
| Đã rời cuộc họp Teams | ❌ Không, đến cuộc gọi sau | ✅ Ghi và chép |
| Không có cuộc gọi Teams từ đầu | ✅ Mic liên lạc mặc định của Windows | ✅ Ghi và chép |

Trong cuộc gọi, app dùng đúng mic mà Teams đang dùng và hiện tên mic trên màn hình.

> [!WARNING]
> - Chỉ nhận trạng thái mic từ **Teams cài trên máy, giao diện tiếng Anh**. App không nhận ra Teams mở trong trình duyệt, Zoom hay Google Meet, nên mic sẽ được ghi đến khi bạn bấm **Dừng**.
> - Lần tắt mic ngắn hơn khoảng 1,1 giây có thể bị bỏ sót. Khi cần nói riêng, hãy tắt mic ít nhất 2 giây.

## Riêng tư và nơi lưu tệp

```mermaid
flowchart LR
    S["🔊 Tiếng máy"] --> R["Nhận dạng<br>ngay trên máy"]
    M["🎙️ Mic của bạn"] --> G{"Mic Teams<br>đang bật?"}
    G -- "Tắt / không rõ" --> X["🚫 Bỏ đi"]
    G -- "Bật" --> V["Giọng bạn"]
    V --> R
    R --> T["💬 Bản chép<br>TXT, SRT"]
    S --> A["🎧 Một tệp .m4a"]
    V --> A
```

*Sơ đồ vẽ trường hợp đang họp Teams và có đánh dấu ghi âm. Không đánh dấu thì chỉ có tiếng máy đi vào phần nhận dạng.*

- **Không gửi đi đâu:** app không tải mô hình, không gửi âm thanh hay bản chép.
- **Âm thanh chỉ được lưu khi bạn đánh dấu ghi âm**, tại `Documents\Meeting Transcriber\live-YYYYMMDD-HHMM.m4a`. App không ghi đè tệp cũ.
- **Dung lượng:** khoảng 43 MB mỗi giờ (AAC 96 kb/s, 48 kHz, mono).
- **Khi app bị tắt đột ngột:** phần đã ghi vẫn còn, có thể mất vài giây cuối. Trình phát có thể không hiện tổng thời lượng.
- **Bản chép không tự lưu.** Hãy xuất TXT hoặc SRT trước khi đóng. Bỏ bản chép không xóa tệp ghi âm.

### Nhật ký chẩn đoán

App desktop ghi nhật ký cục bộ vào `logs/YYYY-MM-DD.log` cạnh tệp EXE, chia theo ngày giờ địa phương. Nhật ký có trạng thái tác vụ, tên thiết bị, số liệu thời gian và lỗi, nhưng không chứa âm thanh, lời chép, tên cuộc họp hay người tham gia, hoặc đường dẫn tệp đầu vào/đầu ra. App không tải nhật ký lên mạng. Khi mở app, nhật ký có ngày cũ hơn 30 ngày sẽ được dọn. Bạn có thể xóa nhật ký mà không ảnh hưởng bản ghi hay bản chép.
Hãy kiểm tra nhật ký trước khi chia sẻ vì tên thiết bị loa và mic có thể chứa tên riêng.

## Phím tắt

| Phím | Tác dụng |
| --- | --- |
| `Ctrl+Enter` | Bắt đầu hoặc dừng |
| `Esc` | Dừng |
| `Ctrl+1` / `Ctrl+2` | Tab Tệp / tab Trực tiếp |
| `Ctrl+O` | Mở tệp WAV hoặc MP4 |
| `Ctrl+S` / `Ctrl+Shift+S` | Xuất TXT / xuất SRT |
| `Ctrl+C` | Sao chép phần đang chọn, hoặc tất cả nếu chưa chọn |
| `Ctrl+Shift+C` | Sao chép toàn bộ |
| `End` | Về dòng mới nhất (khi đang ở khung chat) |
| `Ctrl` và `+` / `-` / `0` | Chữ phụ đề tách rời: lớn hơn / nhỏ hơn / mặc định |

## Giới hạn

- Có thể chép sai hoặc sót từ, nhất là đầu câu. Hãy đối chiếu những nội dung quan trọng.
- Không nhận ra ai đang nói. App chỉ tách **Tôi** (mic) và **Âm thanh máy**.
- Chép mọi âm thanh trên thiết bị đã chọn, gồm cả thông báo và video.
- Mỗi phiên dài tối đa 8 giờ hoặc khoảng 2 MiB văn bản. Phiên dừng nếu thiết bị phát bị mất hoặc máy xử lý không kịp.
- Mất mic không làm dừng phiên; app báo và tiếp tục với tiếng máy.
- Đã thử bằng giọng thật trong cuộc họp Teams một người. Chưa thử họp đông người, phiên 30 phút, tai nghe Bluetooth hoặc đổi mic giữa chừng.

<details>
<summary><b>Gặp sự cố?</b></summary>

| Hiện tượng | Cách xử lý |
| --- | --- |
| Không có chữ nào hiện ra | Kiểm tra đã chọn đúng loa hoặc tai nghe đang phát tiếng; bấm nút làm mới cạnh danh sách |
| "Không đọc được trạng thái micro Teams" | Đổi giao diện Teams sang tiếng Anh và dùng bản cài trên máy |
| "Không tìm thấy micro" | Cắm mic và kiểm tra quyền dùng mic trong cài đặt Windows |
| Lời bị chép hai lần | Đeo tai nghe để mic không thu tiếng loa |
| "Thu âm gián đoạn" | Máy có thể đang quá tải; đóng bớt ứng dụng nặng. Bản chép có thể thiếu một đoạn |

</details>

## Tải bộ nhận dạng giọng nói

Chỉ cần làm một lần:

1. Tải các tệp `.gz` cùng tên từ [bản TinyASR đã cố định](https://huggingface.co/TelegramMessenger/TinyASR/tree/0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239/models).
2. Giải nén vào thư mục `models`, giữ nguyên tên và bỏ đuôi `.gz`.
3. Kiểm tra tệp **đã giải nén** trong PowerShell: `Get-FileHash -Algorithm SHA256 .\models\*`

| Tệp | Dùng cho | SHA-256 |
| --- | --- | --- |
| `vi.tzf` | Tiếng Việt | `6c4f2ad58ad6444bae8c636c98d0ed6ef8305f266bac5769d948dcb366ade31f` |
| `en-ru-uk.tzf` | Tiếng Anh | `78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69` |
| `silero_vad.onnx` | Cả hai | `f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31` |

Chỉ dùng một ngôn ngữ thì có thể bỏ tệp `.tzf` của ngôn ngữ kia. Xem [giấy phép và ghi công của TinyASR](https://github.com/dkaraush/tinyasr/tree/c2e03f26442ab2e4b9e14c3919a85eede2f86d84#license).

## Dành cho người phát triển

Viết bằng Rust, dùng thẳng Win32, WASAPI và Media Foundation; nhận dạng bằng [TinyASR](https://github.com/dkaraush/tinyasr).

**Build app Windows** (Rust stable):

```sh
cargo build --locked --release --features desktop
```

Tệp tạo ra là `target\release\meeting-transcriber.exe`. Để build chéo từ Linux, cài MinGW và thêm `--target x86_64-pc-windows-gnu`; đặt biến `WINDRES` nếu trình biên dịch tài nguyên có tên khác.

**Bản dòng lệnh** (mặc định, chạy cả trên Linux và macOS):

```sh
cargo build --locked --release
./target/release/meeting-transcriber input.wav thu-muc-moi --models /duong/dan/models --lang vi
```

- `--lang` nhận `vi` (mặc định) hoặc `en`.
- Thư mục kết quả phải chưa tồn tại; bên trong sẽ có `transcript.txt` và `transcript.srt`.
- Windows nhận WAV PCM và MP4/AAC; hệ khác chỉ nhận WAV PCM.

**Kiểm tra trước khi gửi thay đổi:**

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

| Nơi | Nội dung |
| --- | --- |
| `src/core/` | Logic thuần, không I/O: khung chat, mốc thời gian, quy tắc mic Teams, ghi MP4 |
| `src/platform/` | Đọc tệp, thu âm, nhận dạng và giao diện Windows |
| [`docs/windows-validation.md`](docs/windows-validation.md) | Quy trình thử trên Windows và cách bật nhật ký chẩn đoán |
| [`docs/architecture-patterns.md`](docs/architecture-patterns.md) | Nguyên tắc kiến trúc |
| [`AGENTS.md`](AGENTS.md) | Quy ước mã nguồn |

## Giấy phép

Tùy chọn [MIT](LICENSE-MIT) hoặc [Apache-2.0](LICENSE-APACHE). Bộ nhận dạng giọng nói có giấy phép riêng.
