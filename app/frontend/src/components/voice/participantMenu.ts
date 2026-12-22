import { openDirect } from '../../stores/directStore';
import { currentUser } from '../../stores/authStore';
import { knownUsers, localPeerId, onlineUsers, serverFeatures } from '../../stores/sessionStore';
import { activeVoiceChannel, allVoiceParticipants, isMuted, isDeafened, toggleMute, toggleDeafen } from '../../stores/voiceStore';
import { callUserHere } from '../../stores/flockStore';
import { ringAvailable, ringUser } from '../../stores/ringStore';
import { channels } from '../../stores/chatStore';
import { mayModerate, moderateVoice, moveVoice } from '../../stores/adminStore';
import { volumeFor, setVolume } from '../../stores/volumeStore';
import { isLocallyMuted, toggleLocalMute } from '../../stores/localMuteStore';
import { openContextMenu, type MenuItem } from '../../ui/ContextMenu';
import type { PopoverAnchor } from '../../ui/popover';
import type { VoiceParticipant } from '../../types';
import { t } from '../../i18n';

export function openParticipantMenu(anchor: PopoverAnchor, userId: string, participant?: VoiceParticipant) {
  const user = () => knownUsers().find((candidate) => candidate.id === userId);
  const devices = allVoiceParticipants().filter(p => p.user_id === userId);
  const selected = participant ?? (devices.length === 1 ? devices[0] : undefined);
  const voice = () => selected && allVoiceParticipants().find(p =>
    p.user_id === userId && p.peer_id === selected.peer_id && p.channel_id === selected.channel_id);
  const self = () => participant ? participant.peer_id === localPeerId() || (localPeerId() === null && userId === currentUser()?.id) : userId === currentUser()?.id;
  const name = user()?.display_name || participant?.username || user()?.username || '';
  const canCallHere = () => (ringAvailable() || serverFeatures().includes('flock')) && !!activeVoiceChannel()
    && onlineUsers().some((online) => online.id === userId) && voice()?.channel_id !== activeVoiceChannel()?.id;
  const items: MenuItem[] = self() ? [
    { kind: 'item', label: t(isMuted() ? 'Unmute' : 'Mute'), icon: 'mic', onSelect: () => void toggleMute() },
    { kind: 'item', label: t(isDeafened() ? 'Undeafen' : 'Deafen'), icon: 'phones', onSelect: () => void toggleDeafen() },
  ] : [
    { kind: 'header', label: name },
    ...(serverFeatures().includes('direct_messages') && userId !== currentUser()?.id
      ? [{ kind: 'item' as const, label: t('Write privately'), icon: 'send' as const, onSelect: () => openDirect(userId) }] : []),
    { kind: 'slider', label: t('Volume'), min: 0, max: 2, step: 0.05, get value() { return volumeFor(userId); },
      get disabled() { return isLocallyMuted(userId); }, format: (value) => `${Math.round(value * 100)}%`,
      onChange: (value) => void setVolume(userId, voice()?.peer_id, value) },
    { kind: 'item', label: t('Mute for me'), icon: 'vol-off', checked: isLocallyMuted(userId),
      onSelect: () => void toggleLocalMute(userId, voice()?.peer_id) },
    // Someone online who is not in the room I am in: ring them, or (an older server) send the silent "Позвать сюда" card.
    ...(canCallHere() ? [ringAvailable()
      ? { kind: 'item' as const, label: t('Call'), icon: 'bell' as const, onSelect: () => void ringUser(userId) }
      : { kind: 'item' as const, label: t('Call here'), icon: 'vol' as const, onSelect: () => void callUserHere(userId) }] : []),
  ];
  const canModerate = () => !self() && !!voice() && mayModerate(userId);
  // Legacy servers ignore peer_id on silence and kick. Check again at click
  // time in case another device joined while the menu was open.
  const precise = () => serverFeatures().includes('peer-moderation') ||
    allVoiceParticipants().filter(p => p.user_id === userId).length === 1;
  if (canModerate()) {
    items.push(
      { kind: 'separator' },
      ...(precise() ? [{ kind: 'item' as const, label: t(voice()?.server_muted ? 'Allow to speak' : 'Silence for everyone'), icon: 'shield' as const,
        onSelect: () => { const p = voice(); if (p && precise() && canModerate()) void moderateVoice(userId, p.server_muted ? 'unmute' : 'mute', p.peer_id); } }] : []),
      { kind: 'submenu', label: t('Move to…'), icon: 'vol',
        items: channels().filter((room) => room.channel_type === 'voice' && room.id !== voice()?.channel_id)
          .map((room) => ({ kind: 'item', label: room.name, onSelect: () => {
            const target = voice();
            if (canModerate() && target && target.channel_id !== room.id && channels().some((channel) => channel.id === room.id && channel.channel_type === 'voice')) {
              void moveVoice(userId, target.peer_id, room.id);
            }
          } })) },
      ...(precise() ? [{ kind: 'item' as const, label: t('Remove from the room'), icon: 'door' as const, danger: true,
        onSelect: () => { const p = voice(); if (p && precise() && canModerate()) void moderateVoice(userId, 'kick', p.peer_id); } }] : []),
    );
  }
  openContextMenu(anchor, items);
}

export function participantContextMenu(event: MouseEvent, userId: string, participant?: VoiceParticipant) {
  event.preventDefault();
  event.stopPropagation();
  (event.currentTarget as HTMLElement).focus();
  openParticipantMenu({ x: event.clientX, y: event.clientY }, userId, participant);
}

export function participantMenuKey(event: KeyboardEvent, userId: string, participant?: VoiceParticipant) {
  if (event.target !== event.currentTarget || !(event.key === 'ContextMenu' || (event.shiftKey && event.key === 'F10'))) return;
  event.preventDefault();
  event.stopPropagation();
  openParticipantMenu(event.currentTarget as HTMLElement, userId, participant);
}
