use crate::dto::*;
use crate::fmt;
use crate::store::*;
use crate::ui::acts;
use crate::ui::kit::*;
use crate::ui::shell::Page;
use leptos::prelude::*;
use std::collections::BTreeSet;

fn bars(title: &'static str, rows: Vec<(String, Vec<Money>)>, link: bool) -> impl IntoView {
    let c = ctx();
    let max = rows
        .iter()
        .map(|(_, m)| m.iter().map(|x| x.cents).sum::<i64>())
        .max()
        .unwrap_or(1)
        .max(1) as f64;
    view! {
        <section class="card">
            <header class="card-head"><h2>{title}</h2></header>
            {if rows.is_empty() {
                view! { <p class="muted">"Nothing yet."</p> }.into_any()
            } else {
                view! {
                    <ul class="bars">
                        {rows.into_iter().map(|(k, m)| {
                            let v = m.iter().map(|x| x.cents).sum::<i64>() as f64;
                            let k2 = k.clone();
                            view! {
                                <li class="bar-row">
                                    {if link {
                                        view! { <button class="link bar-name" on:click=move |_| c.go(Route::Cell(k2.clone()))>{k.clone()}</button> }.into_any()
                                    } else {
                                        view! { <span class="bar-name">{k.clone()}</span> }.into_any()
                                    }}
                                    <span class="bar" aria-hidden="true"><span style:width=format!("{:.1}%", v / max * 100.0)></span></span>
                                    <span class="num bar-value">{fmt::monies(&m)}</span>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }.into_any()
            }}
        </section>
    }
}

#[component]
pub fn CostsPage() -> impl IntoView {
    let c = ctx();
    let data = fetch_on::<CostSummary>(
        || Some("/costs".into()),
        Every::Kinds(&[
            "cost_set",
            "cost_remove",
            "server_set_price",
            "server_join",
            "server_remove",
            "server_dead",
            "cell_create",
            "app_deploy",
            "app_remove",
            "scale_set",
        ]),
    );
    let items = Memo::new(move |_| {
        c.state.with(|s| {
            s.as_ref()
                .map(|s| s.costs.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
    });
    view! {
        <Page
            title="Costs"
            sub="What the comb costs per month: server prices plus shared items."
            actions=ViewFn::from(move || view! {
                <button class="btn sm primary" on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::cost_set(&st, None, None)) }><Icon name="plus" />"Cost item"</button>
            })
        >
            {move || data.with(|d| d.err.clone()).map(|e| view! { <ErrorNote err=e /> })}
            {move || {
                let Some(s) = data.with(|d| d.data.clone()) else {
                    return data.with(|d| d.busy).then(|| view! { <Skeleton lines=6 block=true /> }.into_any());
                };
                let currencies: BTreeSet<String> = s.total.iter().map(|m| m.currency.clone()).collect();
                let mut by_cell: Vec<(String, Vec<Money>)> = s.by_cell.clone().into_iter().collect();
                by_cell.sort_by_key(|(_, m)| -m.iter().map(|x| x.cents).sum::<i64>());
                let mut by_level: Vec<(String, Vec<Money>)> = s.by_level.clone().into_iter().collect();
                by_level.sort_by_key(|(_, m)| -m.iter().map(|x| x.cents).sum::<i64>());
                let missing = s.servers_without_price.clone();
                Some(view! {
                    <div class="kpis">
                        <div class="kpi big">
                            <span class="kpi-label">"Per month"</span>
                            <span class="kpi-value num">{fmt::monies(&s.total)}</span>
                            {(currencies.len() > 1).then(|| view! { <span class="muted small">"Currencies are shown apart; bars add them as equal."</span> })}
                        </div>
                        <div class="kpi">
                            <span class="kpi-label">"Per year"</span>
                            <span class="kpi-value num">{fmt::monies(&s.total.iter().map(|m| Money { cents: m.cents * 12, currency: m.currency.clone() }).collect::<Vec<_>>())}</span>
                        </div>
                        <div class="kpi" class:warn=!missing.is_empty()>
                            <span class="kpi-label">"Servers without a price"</span>
                            <span class="kpi-value num">{missing.len()}</span>
                        </div>
                    </div>
                    <div class="grid-2">
                        {bars("By cell", by_cell, true)}
                        {bars("By level", by_level, false)}
                    </div>
                    {(!missing.is_empty()).then(|| view! {
                        <section class="card warn-card">
                            <header class="card-head"><Icon name="danger" /><h2>"Servers without a price"</h2></header>
                            <p class="muted small">"Their cost is missing from every total above."</p>
                            <ul class="rows">
                                {missing.into_iter().map(|id| {
                                    let id2 = id.clone();
                                    let id3 = id.clone();
                                    view! {
                                        <li class="row">
                                            <Icon name="server" />
                                            <button class="link mono" on:click=move |_| c.go(Route::Server(id2.clone()))>{id.clone()}</button>
                                            <span class="grow"></span>
                                            <button class="btn sm" on:click=move |_| c.open(acts::set_price(&id3, None))>"Set price"</button>
                                        </li>
                                    }
                                }).collect_view()}
                            </ul>
                        </section>
                    })}
                }.into_any())
            }}
            <section class="card">
                <header class="card-head"><h2>"Cost items"</h2><span class="muted small">"Shared costs: storage, backups, links, licences."</span></header>
                {move || {
                    let list = items.get();
                    if list.is_empty() {
                        return view! { <p class="muted">"No items. Server prices are counted on their own."</p> }.into_any();
                    }
                    view! {
                        <ul class="rows">
                            {list.into_iter().map(|i| {
                                let i2 = i.clone();
                                let i3 = i.clone();
                                view! {
                                    <li class="row">
                                        <Icon name="coins" />
                                        <span class="strong">{i.name.clone()}</span>
                                        <span class="muted small">{match &i.scope.cell { Some(cl) => format!("cell {cl}"), None => "whole comb".into() }}</span>
                                        <span class="grow"></span>
                                        <span class="num">{fmt::money(&i.monthly)}</span>
                                        <button class="icon-btn sm" aria-label=format!("Edit {}", i.name) on:click=move |_| { let st = c.state.get_untracked().unwrap_or_default(); c.open(acts::cost_set(&st, Some(&i2), None)) }><Icon name="edit" /></button>
                                        <button class="icon-btn sm" aria-label=format!("Remove {}", i.name) on:click=move |_| c.open(acts::cost_remove(&i3))><Icon name="trash" /></button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    }.into_any()
                }}
            </section>
        </Page>
    }
}
