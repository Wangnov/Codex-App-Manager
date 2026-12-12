import { useEffect, useMemo, useRef, useState } from "react";
import { Check, ListFilter, Search, X } from "lucide-react";
import type { SubmissionDelivery, SubmissionEditor } from "../../services/submission";
import { useI18n } from "../i18n";
import "./submissionRecipientPicker.css";

type Editor = SubmissionEditor & { id: number };
interface Props {
  editors: SubmissionEditor[];
  deliveries: SubmissionDelivery[];
  title: string;
  genre?: string;
  selectedIds: number[];
  confirmedContactIds?: number[];
  onConfirm: (ids: number[], confirmedContactIds: number[]) => void;
  onCancel: () => void;
  onManage?: () => void;
}

const pageSize = 40;
const recipientLimit = 1000;
const initialFilters = { search: "", platform: "", audience: "", category: "", intake: "", unsent: false, selected: false };
const normalize = (value: string) => value.trim().replace(/\s+/gu, " ").toLowerCase();
const intakeOf = (editor: Editor) => editor.intakeMethod || "direct";
const splitGenres = (value: string) => value.split(/[,，、;/；|]/u).map((part) => part.trim()).filter(Boolean);
const options = (values: string[]) => [...new Set(values.filter(Boolean))].sort((a, b) => a.localeCompare(b));

export function SubmissionRecipientPicker({ editors, deliveries, title, genre = "", selectedIds, confirmedContactIds = [], onConfirm, onCancel, onManage }: Props) {
  const { lang } = useI18n();
  const zh = lang.startsWith("zh");
  const t = (cn: string, en: string) => zh ? cn : en;
  const audiences: Record<string, string> = { male: t("男频", "Male audience"), female: t("女频", "Female audience"), both: t("男女频均收", "Both audiences") };
  const intakes: Record<string, string> = { direct: t("可直接投稿", "Direct submission"), contact_first: t("需先联系", "Contact first"), paused: t("暂停收稿", "Intake paused") };
  const contacts = useMemo(() => new Map(editors.filter((e): e is Editor => e.id !== null).map((e) => [e.id, e])), [editors]);
  const [approved, setApproved] = useState(() => new Set(confirmedContactIds));
  const [chosen, setChosen] = useState(() => new Set(selectedIds));
  const [pendingContact, setPendingContact] = useState<number | null>(null);
  const [filters, setFilters] = useState(initialFilters);
  const [page, setPage] = useState(1);
  const [sidePage, setSidePage] = useState(1);
  const [pane, setPane] = useState<"results" | "selected">("results");
  const [showFilters, setShowFilters] = useState(false);
  const [reviewing, setReviewing] = useState(false);
  const [chosenQuery, setChosenQuery] = useState("");
  const [undo, setUndo] = useState<{ chosen: Set<number>; approved: Set<number>; count: number } | null>(null);
  const [notice, setNotice] = useState("");
  const search = useRef<HTMLInputElement>(null);
  const picker = useRef<HTMLElement>(null);
  const resultsList = useRef<HTMLUListElement>(null);
  const selectedList = useRef<HTMLUListElement>(null);
  useEffect(() => { search.current?.focus(); }, []);
  useEffect(() => {
    const node = picker.current;
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.isComposing) { event.preventDefault(); onCancel(); }
    };
    node?.addEventListener("keydown", handleKey);
    return () => node?.removeEventListener("keydown", handleKey);
  }, [onCancel]);
  const rows = useMemo(() => [...contacts.values()].map((editor) => ({ editor, genres: splitGenres(editor.category ?? ""),
    query: normalize([editor.name, editor.email, editor.platform, editor.section, editor.category, editor.note, editor.platformNote].join(" ")) })), [contacts]);
  const facets = useMemo(() => ({ platform: options(rows.map(({ editor }) => editor.platform)),
    audience: options(rows.map(({ editor }) => editor.audience ?? "")), category: options(rows.flatMap((row) => row.genres)) }), [rows]);
  const lastAccepted = useMemo(() => {
    const byEmail = new Map<string, number>();
    const work = normalize(title);
    if (!work) return byEmail;
    for (const d of deliveries) {
      if (d.status !== "sent" || normalize(d.title) !== work) continue;
      const time = d.acceptedAt ?? d.createdAt;
      const email = normalize(d.recipientEmail);
      byEmail.set(email, Math.max(byEmail.get(email) ?? 0, time));
    }
    return byEmail;
  }, [deliveries, title]);
  const cutoff = Date.now() / 1000 - 30 * 86400;
  const draftGenres = new Set(splitGenres(genre).map(normalize));
  const suggested = facets.category.filter((genre) => draftGenres.has(normalize(genre))).slice(0, 2);
  const selected = [...chosen].map((id) => contacts.get(id)).filter((e): e is Editor => !!e);
  const sideTerm = normalize(chosenQuery);
  const sideResults = sideTerm ? selected.filter((e) => normalize([e.name, e.email, e.platform].join(" ")).includes(sideTerm)) : selected;
  const needsReview = new Set(selected.filter((e) => intakeOf(e) !== "direct" && !(intakeOf(e) === "contact_first" && approved.has(e.id))).map(e => e.id));
  const reviewMode = reviewing && needsReview.size > 0;
  const terms = normalize(filters.search).split(" ").filter(Boolean);
  const matches = rows.filter(({ editor, query, genres }) => reviewMode ? needsReview.has(editor.id) :
    terms.every((word) => query.includes(word)) && (!filters.platform || editor.platform === filters.platform) &&
    (!filters.audience || editor.audience === filters.audience || (editor.audience === "both" && ["male", "female"].includes(filters.audience))) &&
    (!filters.category || genres.includes(filters.category)) && (!filters.intake || intakeOf(editor) === filters.intake) &&
    (!filters.selected || chosen.has(editor.id)) && (!filters.unsent || (lastAccepted.get(normalize(editor.email)) ?? 0) < cutoff));
  const batchEligible = matches.filter(({editor}) => intakeOf(editor) === "direct" && !chosen.has(editor.id));
  const matchedSelection = matches.filter(({ editor }) => chosen.has(editor.id)).map(({ editor }) => editor.id);
  const hasSearchCriteria = !!(filters.search.trim() || filters.platform || filters.audience || filters.category || filters.intake || filters.unsent);
  const advancedFilterCount = [filters.platform, filters.audience, filters.category, filters.intake, filters.unsent, filters.selected].filter(Boolean).length;
  const maxPage = Math.max(1, Math.ceil(matches.length / pageSize));
  const shownPage = Math.min(page, maxPage);
  const pageMatches = matches.slice((shownPage - 1)*pageSize, shownPage*pageSize);
  const pageEligible = pageMatches.filter(({editor}) => intakeOf(editor) === "direct" && !chosen.has(editor.id));
  const maxSidePage = Math.max(1, Math.ceil(sideResults.length / pageSize));
  const shownSide = Math.min(sidePage, maxSidePage);
  useEffect(() => { if (resultsList.current) resultsList.current.scrollTop = 0; }, [shownPage, filters, reviewMode]);
  useEffect(() => { if (selectedList.current) selectedList.current.scrollTop = 0; }, [shownSide, sideTerm]);
  function filter<K extends keyof typeof filters>(key: K, value: typeof filters[K]) {
    setFilters((old) => ({ ...old, [key]: value })); setPage(1); setPendingContact(null); setNotice("");
  }
  function remove(id: number) {
    setUndo(null);
    setChosen((old) => { const next = new Set(old); next.delete(id); return next; });
    setApproved((old) => { const next = new Set(old); next.delete(id); return next; });
    setNotice("");
    search.current?.focus({ preventScroll: true });
  }
  function bulkRemove(ids: number[]) {
    const removing = new Set(ids);
    setUndo({ chosen, approved, count: removing.size });
    setChosen(new Set([...chosen].filter((id) => !removing.has(id))));
    setApproved(new Set([...approved].filter((id) => !removing.has(id))));
    setPendingContact(null);
    setNotice("");
  }
  function restoreRemoved() {
    if (!undo) return;
    setChosen(undo.chosen);
    setApproved(undo.approved);
    setUndo(null);
    setNotice(t("已恢复收件人。", "Recipients restored."));
  }
  function add(ids: number[]) {
    const next = new Set([...chosen, ...ids]);
    if (next.size > recipientLimit) {
      setNotice(t("每份稿件最多选择 1000 人，请缩小筛选范围。", "Select up to 1,000 recipients. Narrow your filters."));
      return false;
    }
    setUndo(null); setChosen(next); setNotice(""); return true;
  }
  function acceptContact(id: number) {
    if (!add([id])) return;
    setApproved((old) => new Set([...old, id])); setPendingContact(null);
  }
  function bulkAdd(currentPage: boolean) {
    const eligible = currentPage ? pageEligible : batchEligible;
    if (!add(eligible.map(({editor}) => editor.id))) return;
    const skipped = (currentPage ? pageMatches : matches).filter(({editor}) => intakeOf(editor) !== "direct" && !chosen.has(editor.id)).length;
    setNotice(zh ? `已选入 ${eligible.length} 位可直投编辑，跳过 ${skipped} 位受限编辑。` :
      `Added ${eligible.length} direct recipients. Skipped ${skipped} with intake restrictions.`);
  }
  return <section ref={picker} className="sub-picker" data-pane={pane} aria-label={t("选择收件人", "Choose recipients")}>
      <header className="sub-picker-head"><div><h2>{t("选择收件人", "Choose recipients")}</h2>
        {title.trim() && <p>{title}</p>}</div>
        <button className="mini-action" type="button" onClick={onCancel} title={t("关闭收件人选择", "Close recipient picker")} aria-label={t("关闭收件人选择", "Close recipient picker")}><X aria-hidden="true" /></button></header>
      <nav className="sub-picker-switch" aria-label={t("收件人列表", "Recipient lists")}>
        <button type="button" aria-pressed={pane === "results"} onClick={() => setPane("results")}>{t("筛选结果", "Results")} ({matches.length})</button>
        <button type="button" aria-pressed={pane === "selected"} onClick={() => setPane("selected")}>{t("已选名单", "Selected")} ({selected.length})</button>
      </nav>
      <div className="sub-picker-columns">
        <section className="sub-picker-results" aria-label={t("筛选结果", "Filtered editors")}>
      {!reviewMode && <div className="sub-picker-tools" data-open={showFilters}>
        <div className="sub-picker-search-row">
        <label className="sub-picker-search"><Search aria-hidden="true" /><input ref={search} aria-label={t("搜索编辑和征稿信息", "Search editors and submission guidelines")}
          type="search" placeholder={t("搜索编辑、邮箱、栏目、备注或征稿要求", "Search names, addresses, sections, notes or submission guidelines")}
          value={filters.search} onChange={(e) => filter("search", e.target.value)} /></label>
        <button className="mini-action sub-picker-filter-toggle" type="button" aria-expanded={showFilters} onClick={() => setShowFilters(!showFilters)}>
          <ListFilter aria-hidden="true" />{t("筛选", "Filters")}{advancedFilterCount > 0 && ` (${advancedFilterCount})`}</button>
        </div>
        <div className="sub-picker-facets">
          <label>{t("平台", "Platform")}<select aria-label={t("平台", "Platform")} value={filters.platform} onChange={(e) => filter("platform", e.target.value)}>
            <option value="">{t("全部平台", "All platforms")}</option>{facets.platform.map(v => <option key={v}>{v}</option>)}</select></label>
          <label>{t("频道", "Audience")}<select aria-label={t("频道", "Audience")} value={filters.audience} onChange={(e) => filter("audience", e.target.value)}>
            <option value="">{t("全部频道", "All audiences")}</option>{options(facets.audience.includes("both") ? [...facets.audience, "male", "female"] : facets.audience).map(v =>
              <option key={v} value={v}>{audiences[v] ?? v}</option>)}</select></label>
          <label>{t("题材 / 名录分类", "Genre / directory category")}<select value={filters.category} onChange={(e) => filter("category", e.target.value)}>
            <option value="">{t("全部", "All")}</option>{facets.category.map(v => <option key={v}>{v}</option>)}</select></label>
          <label>{t("收稿方式", "Intake")}<select aria-label={t("收稿方式", "Intake")} value={filters.intake} onChange={(e) => filter("intake", e.target.value)}>
            <option value="">{t("全部方式", "All methods")}</option>{Object.entries(intakes).map(([k,v]) => <option key={k} value={k}>{v}</option>)}</select></label>
        </div>
        <div className="sub-picker-flags">
          {suggested.map((genre) => <button key={genre} type="button" className="mini-action" aria-pressed={filters.category === genre}
            onClick={() => filter("category", filters.category === genre ? "" : genre)}>{t("本稿题材", "Draft genre")} · {genre}</button>)}
          <label><input type="checkbox" disabled={!title.trim()} checked={filters.unsent} onChange={(e) => filter("unsent", e.target.checked)} />
            {t("本稿近 30 天未投", "No submission of this title in 30 days")}</label>
          <label><input type="checkbox" checked={filters.selected} onChange={(e) => filter("selected", e.target.checked)} />{t("只看已选", "Selected only")}</label>
          {Object.values(filters).some(Boolean) && <button type="button" className="linkbtn" onClick={() => {
            setFilters(initialFilters); setPage(1); setPendingContact(null); setNotice(""); search.current?.focus();
          }}>{t("清除筛选", "Clear filters")}</button>}
        </div>
      </div>}
        <div className="sub-picker-bar">
          <strong>{reviewMode ? t("待核实", "Review required") : t("匹配编辑", "Matching editors")} · {matches.length}</strong>
          {reviewMode ? <button type="button" className="mini-action" onClick={() => setReviewing(false)}>{t("返回筛选", "Back to filters")}</button> :
          <div className="sub-picker-bulk">
            {maxPage > 1 && <button type="button" className="mini-action" disabled={!pageEligible.length} onClick={() => bulkAdd(true)}>
              {t("选本页可直投", "Select direct on page")} ({pageEligible.length})</button>}
            <button type="button" className="mini-action" disabled={!batchEligible.length} onClick={() => bulkAdd(false)}
              aria-label={`${t("选中全部匹配的可直投编辑", "Select all matching direct recipients")} (${batchEligible.length})`}>
              {t("全选可直投", "Select all direct")} ({batchEligible.length})</button>
            {hasSearchCriteria && <button type="button" className="mini-action" disabled={!matchedSelection.length} onClick={() => bulkRemove(matchedSelection)}
              aria-label={`${t("移除匹配的已选编辑", "Remove matching selected editors")} (${matchedSelection.length})`}>
              {t("移除匹配", "Remove matching")} ({matchedSelection.length})</button>}
          </div>}</div>
          <ul className="sub-picker-list" ref={resultsList}>{pageMatches.map(({editor:e}) => {
            const intake = intakeOf(e), checked = chosen.has(e.id), last = lastAccepted.get(normalize(e.email));
            return <li key={e.id} className="sub-picker-row" data-selected={checked}>
              <label className="sub-picker-contact"><input type="checkbox" aria-label={e.name + " · " + e.email}
                disabled={!checked && !["direct", "contact_first"].includes(intake)} checked={checked}
                onChange={() => { if (checked) remove(e.id); else if (intake === "contact_first") setPendingContact(e.id); else add([e.id]); }} />
                <span><strong>{e.name}</strong><small>{e.email}</small></span></label>
              <div className="sub-picker-profile"><span>{[e.platform, e.section, audiences[e.audience ?? ""] ?? e.audience,
                e.category && (e.sourceId != null ? t("名录分类", "Directory category") : t("题材", "Genre")) + " · " + (e.category || "")].filter(Boolean).join(" · ")}</span>
                <span className="sub-picker-intake" data-intake={intake}>{intakes[intake] ?? intake}</span></div>
              {e.platformNote && <p className="sub-picker-note"><b>{t("征稿要求", "Guidelines")}</b> {e.platformNote}</p>}
              {e.note && <p className="sub-picker-note"><b>{t("私人备注", "Private note")}</b> {e.note}</p>}
              {last && <small className="sub-picker-date">{t("本稿最近投递", "Last submission of this title")} · {new Date(last*1000).toLocaleDateString(lang)}</small>}
              {(pendingContact === e.id || (checked && intake === "contact_first" && !approved.has(e.id))) && <div className="sub-picker-permission">
                <span>{t("这位编辑要求先联系。", "This editor requires prior contact.")}</span>
                <button type="button" className="mini-action" onClick={() => acceptContact(e.id)}>{t("已联系并获得同意", "I have the editor’s permission")}</button></div>}
            </li>;})}</ul>
          {!matches.length && <div className="sub-picker-empty"><p>{contacts.size ? t("没有匹配的编辑。", "No matching editors.") :
            t("本机编辑名录为空。", "Your editor directory is empty.")}</p>
            {!contacts.size && onManage && <button type="button" className="btn ghost" onClick={onManage}>{t("打开编辑名录", "Open editor directory")}</button>}</div>}
          {maxPage > 1 && <nav className="sub-picker-pager" aria-label={t("编辑列表分页", "Editor pages")}>
            <button type="button" className="mini-action" disabled={shownPage===1} onClick={() => setPage(shownPage-1)}>{t("上一页", "Previous")}</button>
            <span>{shownPage} / {maxPage}</span><button type="button" className="mini-action" disabled={shownPage===maxPage} onClick={() => setPage(shownPage+1)}>{t("下一页", "Next")}</button></nav>}
        </section>
        <aside className="sub-picker-chosen" aria-label={t("已选名单", "Selected recipients")}>
          <div className="sub-picker-bar"><h3>{t("已选名单", "Selected recipients")} · {selected.length}</h3>
            <button type="button" className="mini-action" disabled={!selected.length} onClick={() => bulkRemove(selected.map(e => e.id))}>
              {t("清空名单", "Clear selection")}</button></div>
          {(selected.length > 8 || chosenQuery) && <label className="sub-picker-search"><Search aria-hidden="true" />
            <input type="search" aria-label={t("搜索已选名单", "Search selected recipients")} placeholder={t("搜索已选名单", "Search selected recipients")}
              value={chosenQuery} onChange={(e) => { setChosenQuery(e.target.value); setSidePage(1); }} /></label>}
          {!sideResults.length && <p className="sub-picker-empty">{selected.length ? t("已选名单中没有匹配项", "No selected recipients match") : t("尚未选择收件人", "No recipients selected")}</p>}
          <ul ref={selectedList}>{sideResults.slice((shownSide-1)*pageSize, shownSide*pageSize).map(e => <li key={e.id}><span><strong>{e.name}</strong><small>{e.email}</small></span>
            <button type="button" className="mini-action" title={t("移除 ", "Remove ") + e.email} aria-label={t("移除 ", "Remove ") + e.email} onClick={() => remove(e.id)}><X aria-hidden="true" /></button></li>)}</ul>
          {maxSidePage > 1 && <nav className="sub-picker-pager" aria-label={t("已选名单分页", "Selected recipient pages")}>
            <button type="button" className="mini-action" disabled={shownSide===1} onClick={() => setSidePage(shownSide-1)}>{t("上一页", "Previous")}</button>
            <span>{shownSide} / {maxSidePage}</span><button type="button" className="mini-action" disabled={shownSide===maxSidePage} onClick={() => setSidePage(shownSide+1)}>{t("下一页", "Next")}</button></nav>}
        </aside>
      </div>
      <footer><div className="sub-picker-feedback"><span role="status">
        {notice || (undo && t(`已移除 ${undo.count} 位编辑。`, `Removed ${undo.count} recipients.`))}
      </span>
        {needsReview.size > 0 && <button type="button" className="linkbtn" onClick={() => {
          setReviewing(true); setPage(1); setPane("results"); setNotice(""); setPendingContact(null);
        }}>{t("待核实", "Review required")} ({needsReview.size})</button>}
        {undo && <button type="button" className="linkbtn" onClick={restoreRemoved}>{t("撤销移除", "Undo removal")}</button>}</div>
        <button type="button" className="btn ghost" onClick={onCancel}>{t("取消", "Cancel")}</button>
        <button type="button" className="btn primary" disabled={!!needsReview.size} onClick={() => onConfirm(selected.map(e=>e.id),
          selected.filter(e => intakeOf(e) === "contact_first" && approved.has(e.id)).map(e=>e.id))}><Check aria-hidden="true" />{t("确认收件人", "Confirm recipients")} ({selected.length})</button></footer>
  </section>;
}
