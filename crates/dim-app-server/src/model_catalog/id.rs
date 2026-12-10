use super::tokens::{split_display, split_id, split_tokens};
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rule {
    ProviderExact,
    Qualified,
    Token,
    Canonical { narrowed: bool },
    CustomProvider,
    Merge,
}

impl Rule {
    fn strategy(self, provider_id: &str, model_id: &str, input: &str) -> String {
        match self {
            Rule::ProviderExact => "provider-exact".into(),
            Rule::Qualified => format!("{provider_id}-exact"),
            Rule::Token if model_id == input => format!("{provider_id}-exact"),
            Rule::Token => format!("{provider_id}-token"),
            Rule::Canonical { .. } => format!("{provider_id}-canonical"),
            Rule::CustomProvider => "custom-provider".into(),
            Rule::Merge => format!("{provider_id}-merged"),
        }
    }

    fn score(self) -> f64 {
        match self {
            Rule::ProviderExact | Rule::Qualified | Rule::Token | Rule::CustomProvider => 1.,
            Rule::Canonical { .. } => 0.95,
            Rule::Merge => 0.9,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Rule::ProviderExact => "provider-exact",
            Rule::Qualified => "qualified",
            Rule::Token => "token",
            Rule::Canonical { .. } => "canonical",
            Rule::CustomProvider => "custom-provider",
            Rule::Merge => "merge",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub(super) provider_id: String,
    pub(super) model_id: String,
    rule: Rule,
}

enum Outcome {
    One(Box<Lookup>),
    Ambiguous(Vec<Candidate>),
    None,
}

#[derive(Clone, Copy)]
pub(super) struct Row<'a> {
    provider_id: &'a str,
    entry: &'a ModelEntry,
    tokens: &'a [String],
}

type Numbers = (Option<u64>, Option<u64>, Vec<String>);

impl Row<'_> {
    fn candidate(&self, rule: Rule) -> Candidate {
        Candidate {
            provider_id: self.provider_id.to_owned(),
            model_id: self.entry.model_id.clone(),
            rule,
        }
    }

    fn numbers(&self) -> Numbers {
        let mut efforts = self
            .entry
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.reasoning.as_ref())
            .and_then(|reasoning| reasoning.effort_options.clone())
            .unwrap_or_default();
        efforts.sort();
        (
            self.entry.capabilities.context_window,
            self.entry.capabilities.max_output_tokens,
            efforts,
        )
    }
}

const PLACEHOLDER_LIMITS: &[(&str, u64, u64)] = &[
    ("tokenflux", 4096, 4096),
    ("aihubmix", 8192, 8192),
    ("siliconflow", 131072, 8192),
];

pub(super) fn is_placeholder(provider_id: &str, entry: &ModelEntry) -> bool {
    let Some((_, window, output)) = PLACEHOLDER_LIMITS
        .iter()
        .find(|(id, _, _)| *id == provider_id)
    else {
        return false;
    };
    entry.capabilities.context_window == Some(*window)
        && entry.capabilities.max_output_tokens == Some(*output)
}

pub(super) struct Lookup {
    pub(super) provider_id: String,
    pub(super) entry: ModelEntry,
    pub(super) strategy: String,
    pub(super) score: f64,
    pub(super) rule: &'static str,
    pub(super) narrowed: bool,
    pub(super) suppliers: Vec<FilledLimit>,
}

impl Lookup {
    fn new(
        provider_id: String,
        entry: ModelEntry,
        strategy: String,
        score: f64,
        rule: &'static str,
        narrowed: bool,
    ) -> Self {
        Self {
            provider_id,
            entry,
            strategy,
            score,
            rule,
            narrowed,
            suppliers: Vec::new(),
        }
    }
}

pub(super) struct IdIndex {
    vendor_tokens: HashMap<Vec<String>, Vec<usize>>,
    custom_tokens: HashMap<Vec<String>, Vec<usize>>,
    qualified: HashMap<String, Vec<usize>>,
    rows: Vec<IndexedRow>,
}

struct IndexedRow {
    provider: usize,
    model: usize,
    index: Option<Index>,
    tokens: Vec<String>,
    tag: Option<String>,
    canonical: Option<Vec<String>>,
    display: Vec<String>,
}

impl IdIndex {
    pub(super) fn new(providers: &[CatalogProvider]) -> Self {
        let mut vendor_tokens: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
        let mut custom_tokens: HashMap<Vec<String>, Vec<usize>> = HashMap::new();
        let mut qualified: HashMap<String, Vec<usize>> = HashMap::new();
        let mut rows = Vec::new();
        for (provider, catalog) in providers.iter().enumerate() {
            let role = catalog.metadata.as_ref().and_then(|metadata| metadata.role);
            let own_namespace = catalog
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.vendor_namespace.as_deref());
            let custom = catalog.provider_id == "custom-provider";
            for (model, entry) in catalog.models.iter().enumerate() {
                let model_tokens = split_id(&entry.model_id);
                let position = rows.len();
                let declaration = is_declaration(role, own_namespace, entry);
                if declaration {
                    vendor_tokens
                        .entry(model_tokens.clone())
                        .or_default()
                        .push(position);
                } else if custom {
                    custom_tokens
                        .entry(model_tokens.clone())
                        .or_default()
                        .push(position);
                }
                qualified
                    .entry(entry.model_id.trim().to_lowercase())
                    .or_default()
                    .push(position);
                rows.push(IndexedRow {
                    provider,
                    model,
                    index: if declaration {
                        Some(Index::Vendor)
                    } else if custom {
                        Some(Index::CustomProvider)
                    } else {
                        None
                    },
                    tag: entry
                        .model_id
                        .rsplit_once(':')
                        .map(|(_, tag)| tag.to_lowercase()),
                    tokens: model_tokens,
                    canonical: entry
                        .metadata
                        .as_ref()
                        .and_then(|metadata| metadata.raw.get("canonical_model_id"))
                        .and_then(Value::as_str)
                        .map(|canonical| {
                            let lower = canonical.to_lowercase();
                            let last = lower.rsplit('/').next().unwrap_or(&lower);
                            split_tokens(last)
                        }),
                    display: split_display(&entry.display_name),
                });
            }
        }
        Self {
            vendor_tokens,
            custom_tokens,
            qualified,
            rows,
        }
    }

    fn qualified_rows(&self, id: &str) -> &[usize] {
        self.qualified
            .get(&id.trim().to_lowercase())
            .map(Vec::as_slice)
            .unwrap_or_default()
    }

    fn token_rows(&self, index: Index, query: &[String]) -> Option<(usize, &[usize])> {
        let map = match index {
            Index::Vendor => &self.vendor_tokens,
            Index::CustomProvider => &self.custom_tokens,
        };
        for longest in (1..=query.len()).rev() {
            if let Some(rows) = map.get(&query[..longest]) {
                return Some((longest, rows));
            }
        }
        None
    }

    fn name_rows(&self, index: Index, query: &[String]) -> (Vec<usize>, Vec<usize>) {
        let mut canonical = Vec::new();
        let mut display = Vec::new();
        for (position, row) in self.rows.iter().enumerate() {
            if row.index != Some(index) {
                continue;
            }
            if row
                .canonical
                .as_deref()
                .is_some_and(|tokens| names_tokens(tokens, query))
            {
                canonical.push(position);
            }
            if !row.display.is_empty() && names_tokens(&row.display, query) {
                display.push(position);
            }
        }
        (canonical, display)
    }
}

impl BundledCatalog {
    pub(super) fn identify(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
    ) -> Result<Option<Lookup>, Vec<Candidate>> {
        match self.identify_steps(provider, id, kind) {
            Outcome::One(found) => Ok(Some(*found)),
            Outcome::Ambiguous(candidates) => Err(candidates),
            Outcome::None => Ok(None),
        }
    }

    fn identify_steps(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
    ) -> Outcome {
        self.identify_with_alias(provider, id, kind, true)
    }

    fn identify_with_alias(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
        alias: bool,
    ) -> Outcome {
        if let Some((provider_id, entry)) = self.own_row(provider, id) {
            let strategy = Rule::ProviderExact.strategy(&provider_id, &entry.model_id, id);
            return self.one(provider_id, entry, strategy, Rule::ProviderExact);
        }
        let query = Query::parse(id, provider.glued_prefix.as_deref());
        let found = match self.identify_qualified(id, namespace_of(id)) {
            Outcome::None => match &query {
                Some(query) => self.identify_after_qualified(provider, query, id),
                None => Outcome::None,
            },
            found => found,
        };
        if let Outcome::One(_) = found {
            return found;
        }
        if alias {
            match self.identify_alias(provider, id, kind) {
                Outcome::None => {}
                found => return found,
            }
        }
        match (found, query) {
            (Outcome::Ambiguous(candidates), _) => Outcome::Ambiguous(candidates),
            (_, Some(query)) => self.merge_rows(id, &query, kind),
            (_, None) => Outcome::None,
        }
    }

    fn identify_after_qualified(
        &self,
        provider: &ProviderProjection,
        query: &Query,
        id: &str,
    ) -> Outcome {
        let namespace = namespace_of(id);
        match self.identify_by_tokens(Index::Vendor, query, provider, namespace, Rule::Token, id) {
            Outcome::None => {}
            found => return found,
        }
        match self.identify_by_names(query, provider, namespace, id) {
            Outcome::None => {}
            found => return found,
        }
        match self.identify_by_tokens(
            Index::CustomProvider,
            query,
            provider,
            namespace,
            Rule::CustomProvider,
            id,
        ) {
            Outcome::None => {}
            found => return found,
        }
        self.identify_by_names_in(Index::CustomProvider, query, provider, namespace, id)
    }

    fn identify_alias(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
    ) -> Outcome {
        let Some(target) = provider.model_aliases.get(id.trim()) else {
            return Outcome::None;
        };
        self.identify_with_alias(provider, target, kind, false)
    }

    fn identify_qualified(&self, id: &str, namespace: Option<&str>) -> Outcome {
        let Some(namespace) = namespace else {
            return Outcome::None;
        };
        let owned = self.rows_in(&self.qualified_rows(id));
        let rows = row_refs(&owned);
        let answering: Vec<Row<'_>> = rows
            .into_iter()
            .filter(|row| row.provider_id == namespace)
            .collect();
        let [row] = answering.as_slice() else {
            return match answering.len() {
                0 => Outcome::None,
                _ => Outcome::Ambiguous(
                    answering
                        .iter()
                        .map(|row| row.candidate(Rule::Qualified))
                        .collect(),
                ),
            };
        };
        let strategy = Rule::Qualified.strategy(row.provider_id, &row.entry.model_id, id);
        self.one(
            row.provider_id.to_owned(),
            row.entry.clone(),
            strategy,
            Rule::Qualified,
        )
    }

    fn own_row(&self, provider: &ProviderProjection, id: &str) -> Option<(String, ModelEntry)> {
        if provider.source == Some(ModelSource::Custom) {
            return None;
        }
        if provider.admitted_defaults {
            return provider
                .models
                .iter()
                .find(|model| model.model_id == id)
                .cloned()
                .map(|entry| (provider.provider_id.clone(), entry));
        }
        let entry = self.model(&provider.provider_id, id).or_else(|| {
            provider
                .models
                .iter()
                .find(|model| model.model_id == id)
                .cloned()
        })?;
        Some((provider.provider_id.clone(), entry))
    }

    fn one(&self, provider_id: String, entry: ModelEntry, strategy: String, rule: Rule) -> Outcome {
        let narrowed = matches!(rule, Rule::Canonical { narrowed: true });
        Outcome::One(Box::new(Lookup::new(
            provider_id,
            entry,
            strategy,
            rule.score(),
            rule.word(),
            narrowed,
        )))
    }

    fn rows_in(&self, positions: &[usize]) -> Vec<OwnedRow> {
        positions
            .iter()
            .map(|&position| {
                if let Some(data) = self.data {
                    let row = data.model(position);
                    let mut entry: ModelEntry = bundled_model(row.bytes);
                    drop_undeclared_limits(&mut entry);
                    OwnedRow {
                        provider_id: data.provider(row.provider).id.to_owned(),
                        entry,
                        tokens: row.tokens.iter().map(|token| (*token).to_owned()).collect(),
                    }
                } else {
                    let row = &self.ids.rows[position];
                    OwnedRow {
                        provider_id: self.providers[row.provider].provider_id.clone(),
                        entry: self.providers[row.provider].models[row.model].clone(),
                        tokens: row.tokens.clone(),
                    }
                }
            })
            .collect()
    }

    fn qualified_rows(&self, id: &str) -> Vec<usize> {
        let Some(data) = self.data else {
            return self.ids.qualified_rows(id).to_vec();
        };
        let id = id.trim();
        data.matching(&format!("q\0{}", id.to_ascii_lowercase()))
            .collect()
    }

    fn token_rows(&self, index: Index, query: &[String]) -> Option<(usize, Vec<usize>)> {
        let Some(data) = self.data else {
            return self
                .ids
                .token_rows(index, query)
                .map(|(n, rows)| (n, rows.to_vec()));
        };
        let index = if index == Index::Vendor { "v" } else { "c" };
        for longest in (1..=query.len()).rev() {
            let rows: Vec<_> = data
                .matching(&format!("{index}t\0{}", query[..longest].join("\0")))
                .collect();
            if !rows.is_empty() {
                return Some((longest, rows));
            }
        }
        None
    }

    fn name_rows(&self, index: Index, query: &[String]) -> (Vec<usize>, Vec<usize>) {
        let Some(data) = self.data else {
            return self.ids.name_rows(index, query);
        };
        let index = if index == Index::Vendor { "v" } else { "c" };
        let find = |kind| {
            let mut rows = std::collections::BTreeSet::new();
            for length in 1..=query.len() {
                if !tail_allowed(&query[length..]) {
                    continue;
                }
                for position in
                    data.matching(&format!("{index}{kind}\0{}", query[..length].join("\0")))
                {
                    let row = data.model(position);
                    let tokens = if kind == 'd' {
                        row.display
                    } else {
                        row.canonical
                    };
                    if names_tokens(&tokens, query) {
                        rows.insert(position);
                    }
                }
            }
            rows.into_iter().collect()
        };
        (find('n'), find('d'))
    }

    fn identify_by_tokens(
        &self,
        index: Index,
        query: &Query,
        provider: &ProviderProjection,
        namespace: Option<&str>,
        rule: Rule,
        input: &str,
    ) -> Outcome {
        let Some((longest, rows)) = self.token_rows(index, &query.tokens) else {
            return Outcome::None;
        };
        if !tail_allowed(&query.tokens[longest..]) {
            return Outcome::None;
        }
        let owned = self.rows_in(&rows);
        let rows = row_refs(&owned);
        self.settle(rows, provider, namespace, rule, query, input)
    }

    fn identify_by_names(
        &self,
        query: &Query,
        provider: &ProviderProjection,
        namespace: Option<&str>,
        input: &str,
    ) -> Outcome {
        self.identify_by_names_in(Index::Vendor, query, provider, namespace, input)
    }

    fn identify_by_names_in(
        &self,
        index: Index,
        query: &Query,
        provider: &ProviderProjection,
        namespace: Option<&str>,
        input: &str,
    ) -> Outcome {
        let (canonical, display) = self.name_rows(index, &query.tokens);
        let canonical_owned = self.rows_in(&canonical);
        let display_owned = self.rows_in(&display);
        let canonical = row_refs(&canonical_owned);
        let display = row_refs(&display_owned);
        let display_groups = collapse(display.clone());
        if display_groups.len() == 1 && !display.is_empty() {
            let group = &display_groups[0];
            if canonical.is_empty() {
                return self.settle(
                    group.clone(),
                    provider,
                    namespace,
                    Rule::Canonical { narrowed: true },
                    query,
                    input,
                );
            }
            let inside = |row: &Row<'_>| {
                canonical.iter().any(|c| {
                    c.provider_id == row.provider_id && c.entry.model_id == row.entry.model_id
                })
            };
            if group.iter().all(inside) {
                return self.settle(
                    group.clone(),
                    provider,
                    namespace,
                    Rule::Canonical { narrowed: true },
                    query,
                    input,
                );
            }
            let mut candidates: Vec<Candidate> = group
                .iter()
                .map(|row| row.candidate(Rule::Canonical { narrowed: true }))
                .collect();
            candidates.extend(
                canonical
                    .iter()
                    .map(|row| row.candidate(Rule::Canonical { narrowed: false })),
            );
            return Outcome::Ambiguous(candidates);
        }
        let rows = if canonical.is_empty() {
            display
        } else {
            canonical
        };
        self.settle(
            rows,
            provider,
            namespace,
            Rule::Canonical { narrowed: false },
            query,
            input,
        )
    }

    fn settle(
        &self,
        rows: Vec<Row<'_>>,
        provider: &ProviderProjection,
        namespace: Option<&str>,
        rule: Rule,
        query: &Query,
        input: &str,
    ) -> Outcome {
        if rows.is_empty() {
            return Outcome::None;
        }
        let known_namespace =
            namespace.filter(|namespace| self.provider_ids().any(|id| id == *namespace));
        if let Some(namespace) = known_namespace
            && !rows.iter().any(|row| row.provider_id == namespace)
        {
            return Outcome::Ambiguous(rows.iter().map(|row| row.candidate(rule)).collect());
        }
        let groups = collapse(rows);
        let Some(group) = self.choose(&groups, provider, namespace, query) else {
            return Outcome::Ambiguous(
                groups
                    .iter()
                    .flatten()
                    .map(|row| row.candidate(rule))
                    .collect(),
            );
        };
        let chosen = group
            .iter()
            .find(|row| Some(row.provider_id) == Some(provider.provider_id.as_str()))
            .or_else(|| {
                namespace
                    .and_then(|namespace| group.iter().find(|row| row.provider_id == namespace))
            })
            .unwrap_or_else(|| {
                group
                    .iter()
                    .min_by_key(|row| row.provider_id.len())
                    .unwrap()
            });
        let strategy = rule.strategy(chosen.provider_id, &chosen.entry.model_id, input);
        self.one(
            chosen.provider_id.to_owned(),
            chosen.entry.clone(),
            strategy,
            rule,
        )
    }

    fn choose<'g>(
        &self,
        groups: &'g [Vec<Row<'g>>],
        provider: &ProviderProjection,
        namespace: Option<&str>,
        query: &Query,
    ) -> Option<&'g Vec<Row<'g>>> {
        if groups.len() == 1 {
            return groups.first();
        }
        let own = groups
            .iter()
            .filter(|group| {
                group
                    .iter()
                    .any(|row| row.provider_id == provider.provider_id)
            })
            .collect::<Vec<_>>();
        if own.len() == 1 {
            return Some(own[0]);
        }
        let plan = |group: &&Vec<Row<'_>>| {
            group
                .iter()
                .all(|row| self.is_plan(row.provider_id) == Some(true))
        };
        let (plans, apis): (Vec<_>, Vec<_>) = groups.iter().partition(plan);
        if apis.len() == 1 && !plans.is_empty() {
            return Some(apis[0]);
        }
        let pool = if apis.is_empty() {
            groups.iter().collect()
        } else {
            apis
        };
        if let Some(namespace) = namespace {
            let named = pool
                .iter()
                .filter(|group| group.iter().any(|row| row.provider_id == namespace))
                .collect::<Vec<_>>();
            if named.len() == 1 {
                return Some(named[0]);
            }
        }
        let vendors = pool
            .iter()
            .filter(|group| group.iter().any(|row| row_is_vendor(self, row)))
            .collect::<Vec<_>>();
        if vendors.len() == 1 {
            return Some(vendors[0]);
        }
        if vendors.is_empty() {
            return None;
        }
        let exact = vendors
            .iter()
            .filter(|group| group.iter().any(|row| row.tokens == query.tokens))
            .collect::<Vec<_>>();
        if exact.len() == 1 {
            return Some(exact[0]);
        }
        None
    }
}

fn row_is_vendor(catalog: &BundledCatalog, row: &Row<'_>) -> bool {
    is_declaration(
        catalog.role(row.provider_id),
        catalog.vendor_namespace(row.provider_id).as_deref(),
        row.entry,
    )
}

fn is_declaration(
    role: Option<ProviderRole>,
    own_namespace: Option<&str>,
    entry: &ModelEntry,
) -> bool {
    if role != Some(ProviderRole::Vendor) {
        return false;
    }
    let Some(own) = own_namespace else {
        return true;
    };
    canonical_namespace(entry).is_none_or(|named| named == own)
}

fn canonical_namespace(entry: &ModelEntry) -> Option<&str> {
    let canonical = entry
        .metadata
        .as_ref()?
        .raw
        .get("canonical_model_id")?
        .as_str()?;
    canonical.split_once('/').map(|(namespace, _)| namespace)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Index {
    Vendor,
    CustomProvider,
}

struct Query {
    tokens: Vec<String>,
}

impl Query {
    fn parse(id: &str, glued_prefix: Option<&str>) -> Option<Self> {
        let mut tokens = split_id(id);
        if let Some(glued_prefix) = glued_prefix {
            let prefix = split_tokens(&glued_prefix.to_lowercase());
            if !prefix.is_empty() && tokens.starts_with(&prefix) {
                tokens.drain(..prefix.len());
            }
        }
        (!tokens.is_empty()).then_some(Self { tokens })
    }
}

fn namespace_of(id: &str) -> Option<&str> {
    let segments: Vec<_> = id.trim().split('/').collect();
    (segments.len() > 1).then(|| segments[segments.len() - 2])
}

fn names_tokens<T: AsRef<str>>(tokens: &[T], input: &[String]) -> bool {
    if tokens.is_empty() {
        return false;
    }
    if tokens_equal(tokens, input) {
        return true;
    }
    if tokens.len() > input.len() && tokens_equal(&tokens[..input.len()], input) {
        return tail_allowed(&tokens[input.len()..]);
    }
    input.len() > tokens.len()
        && tokens_equal(tokens, &input[..tokens.len()])
        && tail_allowed(&input[tokens.len()..])
}

fn tail_allowed<T: AsRef<str>>(tail: &[T]) -> bool {
    if tail.is_empty() {
        return true;
    }
    if tail.len() == 3
        && tail[0].as_ref().len() == 4
        && tail
            .iter()
            .all(|token| token.as_ref().chars().all(|c| c.is_ascii_digit()))
    {
        return true;
    }
    tail.iter().all(|token| {
        let token = token.as_ref();
        token == "latest"
            || matches!(token.len(), 4 | 6 | 8) && token.chars().all(|c| c.is_ascii_digit())
    })
}

fn collapse(rows: Vec<Row<'_>>) -> Vec<Vec<Row<'_>>> {
    let mut groups: Vec<(Numbers, Vec<Row<'_>>)> = Vec::new();
    for row in rows {
        let numbers = row.numbers();
        match groups.iter_mut().find(|group| group.0 == numbers) {
            Some(group) => group.1.push(row),
            None => groups.push((numbers, vec![row])),
        }
    }
    groups.into_iter().map(|group| group.1).collect()
}

impl BundledCatalog {
    pub(super) fn lookup(
        &self,
        provider: &ProviderProjection,
        id: &str,
        kind: Option<&str>,
    ) -> Option<Lookup> {
        match self.identify(provider, id, kind) {
            Ok(Some(found)) => Some(found),
            Err(_) | Ok(None) => None,
        }
    }

    fn merge_rows(&self, id: &str, query: &Query, kind: Option<&str>) -> Outcome {
        let input_tag = id.rsplit_once(':').map(|(_, tag)| tag.to_lowercase());
        let positions: Vec<_> = if let Some(data) = self.data {
            (1..=query.tokens.len())
                .flat_map(|length| {
                    data.matching(&format!("a\0{}", query.tokens[..length].join("\0")))
                })
                .filter(|&i| {
                    let row = data.model(i);
                    same_model_with_tag(&row.tokens, row.tag, &query.tokens, input_tag.as_deref())
                })
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        } else {
            self.ids
                .rows
                .iter()
                .enumerate()
                .filter_map(|(i, row)| {
                    same_model_with_tag(
                        &row.tokens,
                        row.tag.as_deref(),
                        &query.tokens,
                        input_tag.as_deref(),
                    )
                    .then_some(i)
                })
                .collect()
        };
        let owned = self.rows_in(&positions);
        let named = row_refs(&owned);
        let (joining, declaring) = joinable(named, kind);
        if joining.is_empty() {
            return Outcome::None;
        }
        let first = joining[0];
        let mut entry = first.entry.clone();
        let fallback = declaring.is_empty().then_some(&first.entry.capabilities);
        let window = minimum(&declaring, |capabilities| capabilities.context_window)
            .or_else(|| Some((first, fallback?.context_window?)));
        let output = minimum(&declaring, |capabilities| capabilities.max_output_tokens)
            .or_else(|| Some((first, fallback?.max_output_tokens?)));
        let efforts = intersection(declaring.iter());
        entry.capabilities.context_window = window.map(|(_, value)| value);
        entry.capabilities.max_output_tokens = output.map(|(_, value)| value);
        if let Some(efforts) = efforts {
            let metadata = entry.metadata.get_or_insert_default();
            metadata.reasoning.get_or_insert_default().effort_options = Some(efforts);
        }
        let suppliers = [("contextWindow", window), ("maxOutputTokens", output)]
            .into_iter()
            .filter_map(|(field, minimum)| {
                let (row, value) = minimum?;
                Some(FilledLimit {
                    field: field.into(),
                    value,
                    provider_id: row.provider_id.to_owned(),
                    model_id: row.entry.model_id.clone(),
                    rule: Rule::Merge.word().into(),
                })
            })
            .collect();
        Outcome::One(Box::new(Lookup {
            provider_id: first.provider_id.to_owned(),
            entry,
            strategy: Rule::Merge.strategy(first.provider_id, &first.entry.model_id, id),
            score: Rule::Merge.score(),
            rule: Rule::Merge.word(),
            narrowed: false,
            suppliers,
        }))
    }
}

fn minimum<'a>(
    rows: &[Row<'a>],
    limit: impl Fn(&CatalogCapabilities) -> Option<u64>,
) -> Option<(Row<'a>, u64)> {
    rows.iter()
        .filter_map(|row| Some((*row, limit(&row.entry.capabilities)?)))
        .min_by_key(|(_, value)| *value)
}

fn same_model_with_tag<T: AsRef<str>>(
    row_tokens: &[T],
    row_tag: Option<&str>,
    input: &[String],
    input_tag: Option<&str>,
) -> bool {
    if row_tag != input_tag {
        return false;
    }
    if tokens_equal(row_tokens, input) {
        return true;
    }
    row_tokens.len() < input.len()
        && tokens_equal(row_tokens, &input[..row_tokens.len()])
        && tail_allowed(&input[row_tokens.len()..])
}

fn joinable<'a>(named: Vec<Row<'a>>, id_kind: Option<&str>) -> (Vec<Row<'a>>, Vec<Row<'a>>) {
    let kind = |row: &Row<'a>| entry_kind(row.entry);
    let kept: Vec<Row<'a>> = match id_kind {
        Some(id_kind) => named
            .into_iter()
            .filter(|row| kind(row).is_none_or(|row_kind| row_kind == id_kind))
            .collect(),
        None if named.iter().any(|row| kind(row).as_deref() == Some("chat")) => named
            .into_iter()
            .filter(|row| kind(row).is_none_or(|row_kind| row_kind == "chat"))
            .collect(),
        None => named,
    };
    let declaring = kept
        .iter()
        .filter(|row| {
            !is_placeholder(row.provider_id, row.entry)
                && row.entry.capabilities.missing_limits().is_empty()
        })
        .copied()
        .collect();
    (kept, declaring)
}

fn intersection<'a>(rows: impl Iterator<Item = &'a Row<'a>>) -> Option<Vec<String>> {
    let declared: Vec<Vec<String>> = rows
        .filter_map(|row| {
            row.entry
                .metadata
                .as_ref()
                .and_then(|m| m.reasoning.as_ref())
                .and_then(|r| r.effort_options.clone())
        })
        .collect();
    let first = declared.first()?;
    Some(
        first
            .iter()
            .filter(|effort| declared.iter().all(|list| list.contains(effort)))
            .cloned()
            .collect(),
    )
}

pub(super) fn variants(s: &str) -> HashSet<String> {
    let c = canonical(s);
    let mut r = HashSet::from([c.clone()]);
    if let Some((_, tail)) = c.rsplit_once('/') {
        r.insert(tail.into());
    }
    r
}

pub(super) fn canonical(s: &str) -> String {
    let lower = s.trim().to_lowercase();
    let mut result = String::new();
    let mut separator = false;
    for ch in lower.trim_prefix("models/").chars() {
        if ch == '_' || ch == ':' || ch.is_whitespace() {
            if !separator {
                result.push('-');
            }
            separator = true;
        } else {
            result.push(ch);
            separator = false;
        }
    }
    result
}

struct OwnedRow {
    provider_id: String,
    entry: ModelEntry,
    tokens: Vec<String>,
}

fn row_refs(rows: &[OwnedRow]) -> Vec<Row<'_>> {
    rows.iter()
        .map(|row| Row {
            provider_id: &row.provider_id,
            entry: &row.entry,
            tokens: &row.tokens,
        })
        .collect()
}

fn tokens_equal<T: AsRef<str>>(left: &[T], right: &[String]) -> bool {
    left.len() == right.len() && left.iter().zip(right).all(|(a, b)| a.as_ref() == b)
}
