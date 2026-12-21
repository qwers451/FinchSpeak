import './styles/winter.css';
import { isSharing, watching } from './stores/screenState';
import { myGameRunning } from './stores/overlayStore';
import { FinchBird } from './ui/FinchBird';
import { createEffect, createMemo, createSignal, onMount, onCleanup, Show } from 'solid-js';
import { currentUser, setCurrentUser, resumeLastSession, resuming } from './stores/authStore';
import { activeChannel, loadChannels } from './stores/chatStore';
import { serverFeatures, setAppError, setServerFeatures } from './stores/sessionStore';
import { subscribeSessionEvents } from './services/sessionEvents';
import { receiveInviteLink } from './stores/inviteLink';
import { api } from './services/api';
import { Sidebar } from './components/Sidebar';
import { TreeView } from './components/tree/TreeView';
import { nestView } from './stores/nestView';
import { prefs } from './stores/settingsStore';
import { startDesktopSync } from './stores/desktop';
import { activeVoiceChannel, joinVoice, restoreAudioDevices, restoreVoiceSettings } from './stores/voiceStore';
import { MembersPanel } from './components/MembersPanel';
import { WinterTree } from './components/WinterTree';
import { MemberActivity } from './components/MemberActivity';
import { ChatArea } from './components/ChatArea';
import { VoicePanel } from './components/VoicePanel';
import { AuthModal } from './components/AuthModal';
import { CertChangedModal, TofuModal } from './components/TofuModal';
import { ConnectionBanner, Splash } from './components/ConnectionBanner';
import { Overlays, SessionEndedScreen } from './components/overlays/Overlays';
import { sessionEnded } from './stores/sessionEnd';
import { ContextMenuHost } from './ui/ContextMenu';
import { FlockCallCards } from './components/voice/FlockCallCard';
import { RingCards } from './components/voice/RingCards';
import { IconSprite, Titlebar, ToastHost } from './ui';
import { AdminModal } from './components/admin/AdminModal';
import { SettingsModal } from './components/settings/SettingsModal';
import { RoomToolWindows } from './components/voice/RoomTools';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { startUpdateChecks } from './stores/updateStore';
import { startAutoIdle } from './stores/idleStore';
import { startGameActivitySync } from './stores/activitySharing';
import { t } from './i18n';
import { describeError } from './i18n/errors';

export function App() {
  let unlisten: UnlistenFn | undefined;
  let disposed = false;
  const [eventsReady, setEventsReady] = createSignal(false);
  const [treeOpen, setTreeOpen] = createSignal(false);
  const treeAvailable = () => serverFeatures().includes('winter_tree');
  const openTree = () => setTreeOpen(true);
  const [activityOpen, setActivityOpen] = createSignal(false);
  const activityAvailable = () => serverFeatures().includes('member_activity');
  const openActivity = () => setActivityOpen(true);
  const userId = createMemo(() => currentUser()?.id);

  createEffect(() => {
    setActivityOpen(false);
    setTreeOpen(false);
    if (!userId()) return;
    let active = true;
    onCleanup(() => { active = false; });
    void api.browserFeatures().then((features) => {
      if (active && features) setServerFeatures(features);
    }).catch(() => {});
  });

  onMount(async () => {
    onCleanup(startGameActivitySync());
    startDesktopSync();
    try {
      const subscriptions = await subscribeSessionEvents();
      if (disposed) { subscriptions.dispose(); return; }
      unlisten = subscriptions.dispose;
      // A finchspeak:// link that started the app arrived before this window listened: take it now.
      const waitingLink = await api.takeInviteLink();
      if (waitingLink) receiveInviteLink(waitingLink);
      // Keys work system-wide, so register them at start, not only on joining a room.
      void restoreAudioDevices(); // the Voice settings page and the out-of-call mic test use the saved devices
      void restoreVoiceSettings();
      const user = await api.getCurrentUser();
      if (disposed) return;
      if (user) {
        setCurrentUser(user);
        await loadChannels();
        await subscriptions.refresh();
      } else {
        await resumeLastSession(() => subscriptions.refresh());
      }
      setEventsReady(true);
    } catch (e) {
      if (!disposed) setAppError(describeError(e));
    } finally {
      if (!disposed && unlisten) setEventsReady(true);
    }
  });

  // Background update checks and automatic idle run only while somebody is signed in.
  const signedIn = createMemo(() => !!currentUser());
  createEffect(() => {
    if (!signedIn()) return;
    onCleanup(startUpdateChecks());
    onCleanup(startAutoIdle());
  });

  onCleanup(() => {
    disposed = true;
    unlisten?.();
  });

  return (
    <div class="shell">
      <IconSprite />
      <Show when={prefs().appearance.theme === 'winter' && prefs().appearance.snow && !prefs().appearance.reduceMotion && !isSharing() && !watching() && !myGameRunning()}>
        <div class="winter-snow" aria-hidden="true">
          {Array.from({ length: 22 }, (_, i) => <i style={{ left: (i * 37 % 100) + '%', 'animation-delay': -(i * 7 % 17) + 's', 'animation-duration': (12 + i % 8) + 's' }} />)}
        </div>
      </Show>
      <Titlebar />
      <ConnectionBanner />
      <Show when={eventsReady() && !resuming()} fallback={<Splash />}>
        <Show when={!sessionEnded()} fallback={<SessionEndedScreen />}>
        <Show when={currentUser()} fallback={<AuthModal />}>
          <Show when={!nestView()} fallback={<TreeView onOpenTree={treeAvailable() ? openTree : undefined} onOpenActivity={activityAvailable() ? openActivity : undefined} />}>
          <div class="app-layout">
            <Sidebar onOpenTree={treeAvailable() ? openTree : undefined} onOpenActivity={activityAvailable() ? openActivity : undefined} />
            <Show when={activeChannel()} fallback={
              <div class="splash" style={{ background: 'var(--bg-app)' }}>
                <FinchBird size={260} />
                <h2>{t('Welcome to FinchSpeak')}</h2>
                <p class="t2">{t('Pick a channel on the left to start chatting or talking.')}</p>
              </div>
            }>
              <Show when={activeChannel()?.channel_type === 'text'} fallback={
                <Show when={activeVoiceChannel()?.id === activeChannel()?.id} fallback={
                  <main class="main voice-room">
                    <h3 class="room-title">{activeChannel()?.name}</h3>
                    <button class="btn primary" onClick={() => { const room = activeChannel(); if (room) void joinVoice(room); }}>{t('Join voice room')}</button>
                  </main>
                }><VoicePanel /></Show>
              }>
                <ChatArea />
              </Show>
            </Show>
            <Show when={prefs().appearance.showMembers}><MembersPanel /></Show>
          </div>
          </Show>
          <Show when={treeOpen() && treeAvailable()}><WinterTree onClose={() => setTreeOpen(false)} /></Show>
          <Show when={activityOpen() && activityAvailable()}><MemberActivity onClose={() => setActivityOpen(false)} /></Show>
        </Show>
        </Show>
      </Show>
      <Overlays />
      <TofuModal />
      <CertChangedModal />
      <AdminModal />
      <SettingsModal />
      <RoomToolWindows />
      <ToastHost />
      <FlockCallCards />
      <RingCards />
      <ContextMenuHost />
    </div>
  );
}
