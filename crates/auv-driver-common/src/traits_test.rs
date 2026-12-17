use super::*;
use crate::DriverError;

struct MediaFixture;
impl MediaCapability for MediaFixture {
  fn now_playing(&self) -> DriverResult<NowPlayingState> {
    Ok(NowPlayingState {
      present: true,
      title: Some("Fixture track".into()),
      ..Default::default()
    })
  }
  fn control_media(&self, _command: MediaCommand) -> DriverResult<MediaControlOutcome> {
    Err(DriverError::unsupported("media.control_media"))
  }
}

#[test]
fn media_consumers_require_only_the_media_contract() {
  fn title(media: &impl MediaCapability) -> DriverResult<Option<String>> {
    Ok(media.now_playing()?.title)
  }
  assert_eq!(title(&MediaFixture).unwrap().as_deref(), Some("Fixture track"));
  assert!(matches!(
    MediaFixture.control_media(MediaCommand::Play),
    Err(DriverError::Unsupported {
      operation: "media.control_media",
      ..
    })
  ));
}
