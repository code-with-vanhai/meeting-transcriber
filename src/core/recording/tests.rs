use super::*;

const ORIGIN: u64 = 10_000_000;

fn at(sample: u64) -> u64 {
    ORIGIN + sample * TICKS_PER_SAMPLE
}

fn mixer() -> (Input, Input, Mixer) {
    let (speaker, s) = Input::queue();
    let (mic, m) = Input::queue();
    (speaker, mic, Mixer::new(ORIGIN, s, m))
}

#[test]
fn delayed_and_unequal_packets_keep_offsets_on_the_same_clock() {
    let (mut speaker, mut mic, mut mixer) = mixer();
    speaker.packet(at(1), &[800, 800, 800, 800]);
    speaker.packet(at(6), &[800, 800]);
    mic.packet(at(3), &[1600, 1600, 1600, 1600]);
    // The next mic packet overlaps by one sample; its remaining PCM stays at 7.
    mic.packet(at(6), &[8000, 2400]);
    drop((speaker, mic));
    let mut block = [0; 16];
    assert_eq!(mixer.poll(at(20), 0, &mut block), Some(8));
    assert_eq!(&block[..8], &[0, 300, 300, 900, 900, 600, 900, 1200]);
    assert_eq!(mixer.poll(at(20), 0, &mut block), None);
}

#[test]
fn simultaneous_full_scale_pcm_has_headroom_and_no_wrap() {
    let (mut speaker, mut mic, mut mixer) = mixer();
    speaker.packet(at(0), &[i16::MAX, i16::MIN]);
    mic.packet(at(0), &[i16::MAX, i16::MIN]);
    let mut block = [0; 2];
    assert_eq!(mixer.poll(at(2), 0, &mut block), Some(2));
    assert_eq!(block, [24575, -24576]);
}

#[test]
fn mid_packet_mute_preserves_earlier_mic_and_continuous_speaker() {
    let (mut speaker, mut mic, mut mixer) = mixer();
    speaker.packet(at(0), &[800; 6]);
    mic.packet(at(0), &[1600; 6]);
    let mut head = [0; 2];
    assert_eq!(mixer.poll(at(2), 0, &mut head), Some(2));
    assert_eq!(head, [900, 900]);
    drop(mic);
    let mut tail = [0; 4];
    assert_eq!(mixer.poll(at(6), at(3), &mut tail), Some(4));
    assert_eq!(tail, [900, 300, 300, 300]);
}

#[test]
fn missing_mic_does_not_delay_or_truncate_speaker() {
    let (mut speaker, mic, mut mixer) = mixer();
    drop(mic);
    speaker.packet(at(0), &[800; 4]);
    let mut block = [0; 4];
    assert_eq!(mixer.poll(at(4), 0, &mut block), Some(4));
    assert_eq!(block, [300; 4]);
    speaker.packet(at(4), &[1600; 4]);
    drop(speaker);
    assert_eq!(mixer.poll(at(8), 0, &mut block), Some(4));
    assert_eq!(block, [600; 4]);
    assert_eq!(mixer.poll(at(8), 0, &mut block), None);
}

#[test]
fn stalled_source_cannot_shift_speaker_or_end_recording_on_late_arrival() {
    let (mut speaker, mut mic, mut mixer) = mixer();
    speaker.packet(at(0), &[800; 4]);
    let mut block = [0; 4];
    assert_eq!(mixer.poll(at(16_000), 0, &mut block), Some(4));
    assert_eq!(block, [300; 4]);
    mic.packet(at(0), &[24_000; 3]); // completely stale
    mic.packet(at(2), &[1600; 4]); // last two samples still fit
    speaker.packet(at(4), &[2400; 4]);
    assert_eq!(mixer.poll(at(16_000), 0, &mut block), Some(4));
    assert_eq!(block, [1500, 1500, 900, 900]);
}

#[test]
fn long_clock_jump_is_bounded_per_poll_and_a_delayed_packet_still_fits() {
    let (mut speaker, mic, mut mixer) = mixer();
    // One hour of silence becomes one 100 ms block, not an hour of encoding.
    let mut block = [1; 1600];
    let now = at(3600 * 16_000);
    assert_eq!(mixer.poll(now, 0, &mut block), Some(1600));
    assert_eq!(block, [0; 1600]);
    speaker.packet(at(1601), &[800]);
    drop(mic);
    assert_eq!(mixer.poll(now, 0, &mut block), Some(1600));
    assert_eq!(block[0..3], [0, 300, 0]);
}

#[test]
fn recording_queue_survives_fifteen_seconds_of_writer_stall_and_bounds_overload() {
    let (mut s, _mic, mut mixer) = mixer();
    for n in 0..1500 {
        s.packet(at(n * 160), &[800; 160]);
    }
    assert!(!mixer.overflowed());
    let mut block = [0; 1600];
    assert_eq!(mixer.poll(at(250_000), 0, &mut block), Some(1600));
    assert_eq!(block, [300; 1600]);
    for n in 1500..1800 {
        s.packet(at(n * 160), &[800; 160]);
    }
    assert!(mixer.overflowed());
}

fn unique_folder(label: &str) -> io::Result<PathBuf> {
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?;
    Ok(std::env::temp_dir().join(format!(
        "meeting-recording-{label}-{}-{}",
        std::process::id(),
        time.as_nanos()
    )))
}

#[test]
fn recording_off_leaves_missing_folder_untouched_and_on_creates_one_file() -> io::Result<()> {
    let folder = unique_folder("disabled")?;
    let request = Request {
        folder: Some(folder.clone()),
        stem: "live".into(),
    };
    let start = |request: Request, _: Inbox, _: Inbox| request.open().map(drop);
    let (mut speaker, mut mic) = arm(None, start)?;
    speaker.packet(at(0), &[800]);
    mic.packet(at(0), &[1600]);
    assert!(!folder.try_exists()?);
    arm(Some(request), start)?;
    let files = folder
        .read_dir()?
        .map(|entry| entry.map(|e| e.file_name()))
        .collect::<io::Result<Vec<_>>>()?;
    fs::remove_dir_all(folder)?;
    assert_eq!(files, ["live.m4a"]);
    Ok(())
}

#[test]
fn folder_failure_disconnects_only_the_writer_queue() -> io::Result<()> {
    let path = unique_folder("blocked")?;
    fs::write(&path, "not a folder")?;
    let (mut input, rx) = Input::queue();
    let request = Request {
        folder: Some(path.clone()),
        stem: "live".into(),
    };
    let result = request.open();
    drop(rx.receiver);
    input.packet(at(0), &[8]);
    input.packet(at(1), &[9]);
    assert!(!rx.overflow.load(Ordering::Acquire));
    let error = result
        .err()
        .ok_or_else(|| io::Error::other("unexpected recording file"))?;
    let message = error.to_string();
    assert!(message.starts_with("Không tạo được bản ghi âm trong thư mục"));
    assert!(message.contains(&*path.to_string_lossy()));
    assert_eq!(fs::read(&path)?, b"not a folder");
    fs::remove_file(path)
}

#[test]
fn files_are_paired_without_overwriting_audio_or_transcript() -> io::Result<()> {
    let folder = unique_folder("names")?;
    fs::create_dir(&folder)?;
    let result = (|| -> io::Result<()> {
        fs::write(folder.join("live.txt"), "old text")?;
        fs::write(folder.join("live-2.m4a"), "old audio")?;
        fs::write(folder.join("live-3-mic.m4a"), "old mic")?;
        let output = open(&folder, "live")?;
        assert_eq!(output.path, folder.join("live-4.m4a"));
        assert_eq!(fs::read(folder.join("live-2.m4a"))?, b"old audio");
        Ok(())
    })();
    result.and(fs::remove_dir_all(folder))
}
