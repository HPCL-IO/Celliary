use super::*;

fn health(pair: &[MeshEnd; 2]) -> (&'static str, &'static str) {
    for (kind, label) in [
        ("down", "Interface down"),
        ("missing", "Missing peer"),
        ("never", "No handshake"),
        ("stale", "Stale handshake"),
    ] {
        if pair.iter().any(|end| end.status == kind) {
            return ("danger", label);
        }
    }
    if pair.iter().all(|end| end.status == "healthy") {
        ("healthy", "Healthy")
    } else {
        ("unknown", "No report")
    }
}

fn measured(value: Option<u64>) -> String {
    value.map(fmt::bytes).unwrap_or_else(|| "—".into())
}

fn pair_row(pair: [MeshEnd; 2], mesh: bool) -> impl IntoView {
    let (tone, label) = health(&pair);
    let [a, b] = pair;
    let clock = ctx().clock;
    let rtt = |ms: Option<f64>| ms.map(fmt::ms).unwrap_or_else(|| "—".into());
    let age = move |t: Option<u64>| {
        t.map(|v| fmt::ago(v, clock.get()))
            .unwrap_or_else(|| "—".into())
    };
    view! {
        <tr>
            <td class="nowrap"><ServerLink id=a.server /><br/><ServerLink id=b.server /></td>
            <td class="nowrap"><span class="chip-row"><span class=format!("dot s-{tone}")></span>{label}</span></td>
            <td class="num nowrap">{rtt(a.rtt_ms)}<br/>{rtt(b.rtt_ms)}</td>
            {mesh.then(|| view! {
                <td class="num nowrap">{move || age(a.handshake_ms)}<br/>{move || age(b.handshake_ms)}</td>
                <td class="num nowrap">{measured(a.rx)}<br/>{measured(b.rx)}</td>
                <td class="num nowrap">{measured(a.tx)}<br/>{measured(b.tx)}</td>
            })}
        </tr>
    }
}

fn summary(net: PrivateNetwork) -> AnyView {
    let clock = ctx().clock;
    let mesh = net.wireguard;
    let reporting = net.servers.iter().filter(|s| s.at_ms != 0).count();
    let healthy = net
        .links
        .iter()
        .filter(|p| health(p).0 == "healthy")
        .count();
    let peak = net
        .links
        .iter()
        .flatten()
        .filter_map(|e| e.rtt_ms)
        .reduce(f64::max);
    let total = net.servers.len();
    let count = net.links.len();
    let kind = if mesh {
        "WireGuard links"
    } else {
        "Server pairs"
    };
    let title = if mesh {
        "WireGuard mesh"
    } else {
        "Private network"
    };
    let hint = if mesh {
        format!(
            "Both peers need a handshake within {}. Traffic counters are per peer.",
            fmt::span(net.handshake_limit_ms)
        )
    } else {
        "Both servers need recent latency measurements.".to_owned()
    };
    let tone = if healthy < count { "warn" } else { "" };
    let peak = peak.map(fmt::ms).unwrap_or_else(|| "—".into());
    let at = net.at_ms;
    view! {
        <div class="kpis four">
            <Kpi label="Servers" icon="server" value=Signal::derive(move ||format!("{reporting} of {total}"))
                sub=Signal::derive(||"recent agent reports".to_owned()) tone=Signal::derive(move ||if reporting<total {"warn".into()}else{String::new()}) />
            <Kpi label=kind icon="tunnel" value=Signal::derive(move ||if count==0 {"—".into()} else {format!("{healthy} of {count}")})
                sub=Signal::derive(||"healthy on both ends".to_owned()) tone=Signal::derive(move ||tone.to_owned()) />
            <Kpi label="Highest RTT" icon="activity" value=Signal::derive(move ||peak.clone()) sub=Signal::derive(||"between servers".to_owned()) />
            <Kpi label="OpenZiti" icon="network" value=Signal::derive(||"Disabled".to_owned()) sub=Signal::derive(||"private network mode".to_owned()) />
        </div>
        <section class="card">
            <header class="card-head">
                <Icon name="tunnel" /><h2>{title}</h2><span class="chip">{net.cell}</span>
                <span class="grow"></span>
                <span class="muted small">{move ||format!("Updated {}",fmt::ago(at,clock.get()))}</span>
            </header>
            {if net.links.is_empty() {
                view!{ <p class="muted">"No other server in this cell."</p> }.into_any()
            } else {
                view!{
                    <div class="table-wrap">
                        <table class="table">
                            <thead><tr>
                                <th>"Servers"</th><th>"Status"</th><th>"Round trip"</th>
                                {mesh.then(|| view!{<th>"Last handshake"</th><th>"Received"</th><th>"Sent"</th>})}
                            </tr></thead>
                            <tbody>{net.links.into_iter().map(|p|pair_row(p,mesh)).collect_view()}</tbody>
                        </table>
                    </div>
                    <footer class="card-foot"><span class="muted small">{hint}</span></footer>
                }.into_any()
            }}
        </section>
        <section class="card">
            <header class="card-head"><Icon name="server"/><h2>"Server reports"</h2></header>
            <ul class="rows dense">
                {net.servers.into_iter().map(|s| {
                    let (tone,label) = match s.interface.as_str() {
                        "up" => ("healthy", "wg-mesh up"),
                        "down" => ("danger", "wg-mesh down"),
                        "absent" if mesh => ("danger", "wg-mesh missing"),
                        "absent" => ("healthy", "Private network"),
                        _ if s.at_ms==0 => ("unknown","No recent report"),
                        _ => ("unknown", "Interface unavailable"),
                    };
                    view! { <li class="row">
                        <span class=format!("dot s-{tone}")></span><ServerLink id=s.server/>
                        <span class="small">{label}</span><span class="grow"></span>
                        <span class="muted small">{move || if s.at_ms==0 {"—".into()} else {fmt::ago(s.at_ms,clock.get())}}</span>
                    </li> }
                }).collect_view()}
            </ul>
        </section>
    }.into_any()
}

#[component]
pub(super) fn PrivatePage(status: RwSignal<Load<NetStatus>>) -> impl IntoView {
    view! {
        <Page title="Network" sub="Live connectivity between the servers in this cell.">
            {move || status.with(|load| {
                if let Some(err) = &load.err {
                    if err.status==404 && err.message.eq_ignore_ascii_case("duty net") {
                        return view!{ <div class="note warn"><Icon name="danger"/><p>"This agent does not report private network status. Update the agent to view server links."</p></div> }.into_any();
                    }
                    return view! { <ErrorNote err=err.clone() what="Network status is unavailable."/> }.into_any();
                }
                match load.data.as_ref().and_then(|s|s.private_network.clone()) {
                    Some(net)=>summary(net),
                    None=> view!{ <Skeleton lines=4/> }.into_any(),
                }
            })}
        </Page>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_good_end_is_insufficient() {
        let endpoint = |status: &str| MeshEnd {
            server: "node".into(),
            status: status.into(),
            rtt_ms: None,
            handshake_ms: None,
            tx: None,
            rx: None,
        };
        for (state, tone) in [
            ("healthy", "healthy"),
            ("never", "danger"),
            ("stale", "danger"),
            ("unknown", "unknown"),
            ("new_state", "unknown"),
            ("missing", "danger"),
            ("down", "danger"),
        ] {
            assert_eq!(health(&[endpoint("healthy"), endpoint(state)]).0, tone);
            assert_eq!(health(&[endpoint(state), endpoint("healthy")]).0, tone);
        }
        assert_eq!(measured(None), "—");
    }
}
