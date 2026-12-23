import { createSignal, onMount, Show } from 'solid-js';
import { api, type DoubleProvider } from '../../services/api';
import { currentUser, nativeSessionGeneration } from '../../stores/sessionOwner';
import { locale } from '../../i18n';
import { Button } from '../../ui';
import '../../styles/double.css';

const l = (ru: string,en: string) => locale()==='ru' ? ru : en;
export function DoubleSettings() {
  const owner = currentUser()!.id;
  const generation = nativeSessionGeneration();
  const [config,setConfig] = createSignal<DoubleProvider>();
  const [endpoint,setEndpoint] = createSignal('');
  const [model,setModel] = createSignal('');
  const [key,setKey] = createSignal('');
  const [limit,setLimit] = createSignal(500);
  const [busy,setBusy] = createSignal(false);
  const [confirm,setConfirm] = createSignal(false);
  const [feedback,setFeedback] = createSignal('');
  const request = async (action: 'status'|'save'|'test'|'clear') => {
    setBusy(true); setFeedback('');
    try {
      const params = action==='test'||action==='save' ? { action, endpoint:endpoint(), key:key(), model:model(), limit:limit() } : { action };
      const result = await api.doubleConfig(owner,generation,params);
      setConfig(result);
      if (action!=='test') {
        setEndpoint(result.endpoint ?? 'https://api.openai.com/v1');
        setModel(result.model ?? ''); setKey(''); setLimit(result.limit);
      }
      if(action==='test') setFeedback(l('Модель ответила.','Model replied.'));
      if(action==='save') setFeedback(l('Настройки сохранены.','Settings saved.'));
    } catch {
      setFeedback(l('Не удалось выполнить запрос. Проверьте адрес, модель, ключ и дневной лимит.','Request failed. Check the address, model, key and quota.'));
    } finally { setBusy(false); }
  };
  onMount(() => void request('status'));
  return <section class="dbl dbl-config">
    <h2>{l('ИИ для игр','Game AI')}</h2>
    <p>{l('«Подмена» использует один совместимый с OpenAI API для всего сервера. Внешний сервис получает тексты игры и настройки двойника.',
      'Double Act uses one OpenAI-compatible API per server. It receives game text and double settings.')}</p>
    <fieldset disabled={busy()}>
      <label>{l('Базовый адрес API','API base URL')}<input type="url" value={endpoint()} onInput={e=>setEndpoint(e.currentTarget.value)} /></label>
      <label>{l('Модель','Model')}<input autocomplete="off" placeholder="model-id" value={model()} onInput={e=>setModel(e.currentTarget.value)} /></label>
      <label>{l('API-ключ','API key')}<input type="password" autocomplete="new-password" placeholder={config()?.configured ? l('Сохранён на сервере','Saved on server') : 'sk-…'}
        value={key()} onInput={e=>setKey(e.currentTarget.value)} /></label>
      <label>{l('Запросов в сутки','Calls per day')}<input type="number" min="1" max="100000" value={limit()} onInput={e=>setLimit(e.currentTarget.valueAsNumber)} /></label>
      <small>{l('Сегодня использовано','Used today')} · {config()?.used ?? 0} / {config()?.limit ?? 500} · UTC</small>
      <div class="dbl-actions">
        <Button variant="secondary" onClick={()=>void request('test')}>{l('Проверить','Test')}</Button>
        <Button variant="primary" disabled={!model().trim() || !endpoint().trim() || !(limit()>=1)} onClick={()=>void request('save')}>{l('Сохранить','Save')}</Button>
        <Show when={config()?.configured}><Button variant="danger-ghost" onClick={()=>setConfirm(true)}>{l('Отключить','Disconnect')}</Button></Show>
      </div>
    </fieldset>
    <span role="status">{busy() ? l('Подключение…','Connecting…') : feedback()}</span>
    <Show when={confirm()}><div class="dbl-actions">
      <Button variant="danger" onClick={()=>{setConfirm(false);void request('clear')}}>{l('Удалить ключ','Delete key')}</Button>
      <Button variant="secondary" onClick={()=>setConfirm(false)}>{l('Отмена','Cancel')}</Button>
    </div></Show>
  </section>;
}
