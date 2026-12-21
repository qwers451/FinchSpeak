import { Button } from '../ui';
import { t } from '../i18n';

export function WinterEntry(props: { open: () => void }) {
  return (
    <Button size="sm" variant="ghost" class="member-activity-entry winter-entry" aria-haspopup="dialog" onClick={props.open}>
      <svg viewBox="0 0 22 22" width="18" height="18" fill="none" aria-hidden="true">
        <path d="M11 3 5.5 10H8l-5 7h16l-5-7h2.5L11 3ZM11 17v3" stroke="currentColor"
          stroke-width="1.6" stroke-linejoin="round" stroke-linecap="round" />
        <path d="m11 1 .8 1.8 2 .2-1.5 1.3.4 2-1.7-1-1.7 1 .4-2L8.2 3l2-.2Z" fill="var(--yellow)" />
        <circle cx="10" cy="12" r="1.2" fill="var(--yellow)" />
        <circle cx="14" cy="14" r="1" fill="var(--red-text)" />
      </svg>
      {t('Winter tree')}
    </Button>
  );
}
