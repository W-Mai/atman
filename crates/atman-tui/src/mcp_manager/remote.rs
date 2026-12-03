use atman_proto::mcp_browser::{McpBrowseTarget, McpCatalogEntry, McpListing};
use atman_runtime::mcp::McpServerStatus;

use crate::{
    ControlSender, TuiControl,
    control::{ControlTicket, RemoteHost, ViewAddress, ViewBinding},
};

use super::McpBrowserTab;

pub enum Command {
    Browse {
        target: McpBrowseTarget,
        offset: usize,
    },
    Test {
        server: String,
    },
    Reload,
}

pub enum Reply {
    Servers {
        page: Page,
        servers: Vec<McpServerStatus>,
    },
    Entries {
        page: Page,
        server: String,
        listing: McpListing,
        entries: Vec<McpCatalogEntry>,
    },
    Tested {
        server: String,
        tools: usize,
    },
    Reloaded,
}

#[derive(Default)]
pub struct Page {
    pub offset: usize,
    pub count: usize,
    pub total: usize,
}

impl Page {
    pub(crate) fn target(&self, next: bool) -> Option<usize> {
        if next {
            let next = self.offset + self.count;
            (self.count != 0 && next < self.total).then_some(next)
        } else {
            (self.offset != 0).then_some(self.offset.saturating_sub(48))
        }
    }
}

pub(super) struct Entries {
    pub page: Page,
    pub server: String,
    pub listing: McpListing,
    pub rows: Vec<McpCatalogEntry>,
}

pub struct Browser {
    pub host: RemoteHost,
    pub(crate) binding: ViewBinding,
    pub servers: Vec<McpServerStatus>,
    pub(super) page: Page,
    pub(super) entries: Option<Entries>,
    pub(crate) pending: Option<ControlTicket>,
    pub(crate) feedback: Option<String>,
}

impl Browser {
    pub(crate) fn open(tx: &ControlSender) -> Option<Self> {
        let binding = tx.binding()?;
        let ViewAddress::Remote { host, .. } = &binding.flow else {
            return None;
        };
        let mut browser = Self {
            host: host.clone(),
            binding: binding.clone(),
            servers: Vec::new(),
            page: Page::default(),
            entries: None,
            pending: None,
            feedback: None,
        };
        browser.servers(tx, 0);
        Some(browser)
    }

    pub(crate) fn request(&mut self, tx: &ControlSender, command: Command) {
        if self.pending.is_some() || tx.binding() != Some(&self.binding) {
            return;
        }
        self.feedback = None;
        match tx.send_tracked(TuiControl::RemoteMcp(command)) {
            Ok(Some(ticket)) => self.pending = Some(ticket),
            _ => self.feedback = Some("Host connection unavailable".into()),
        }
    }

    pub(crate) fn servers(&mut self, tx: &ControlSender, offset: usize) {
        self.request(
            tx,
            Command::Browse {
                target: McpBrowseTarget::Servers,
                offset,
            },
        );
    }

    pub(crate) fn entries(
        &mut self,
        tx: &ControlSender,
        server: String,
        tab: McpBrowserTab,
        offset: usize,
    ) {
        let target = McpBrowseTarget::Entries {
            server,
            listing: listing(tab),
        };
        self.request(tx, Command::Browse { target, offset });
    }

    pub(super) fn current_entries(&self, server: &str, tab: McpBrowserTab) -> Option<&Entries> {
        self.entries
            .as_ref()
            .filter(|page| page.server == server && page.listing == listing(tab))
    }

    pub(crate) fn current_page(&self, server: Option<&str>, tab: McpBrowserTab) -> Option<&Page> {
        match server {
            Some(server) => self
                .current_entries(server, tab)
                .map(|entries| &entries.page),
            None => Some(&self.page),
        }
    }

    pub(crate) fn apply(&mut self, reply: Reply) {
        match reply {
            Reply::Servers { page, servers } => {
                self.page = page;
                self.servers = servers;
                self.entries = None;
            }
            Reply::Entries {
                page,
                server,
                listing,
                entries,
            } => {
                self.entries = Some(Entries {
                    page,
                    server,
                    listing,
                    rows: entries,
                });
            }
            Reply::Tested { server, tools } => {
                self.feedback = Some(format!("{server} connected · {tools} tools"));
            }
            Reply::Reloaded => {
                self.entries = None;
                self.feedback = Some("MCP servers reloaded".into());
            }
        }
    }
}

fn listing(tab: McpBrowserTab) -> McpListing {
    match tab {
        McpBrowserTab::Tools => McpListing::Tools,
        McpBrowserTab::Resources => McpListing::Resources,
        McpBrowserTab::Prompts => McpListing::Prompts,
    }
}
