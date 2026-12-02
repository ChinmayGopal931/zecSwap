use alloy::sol;

use super::{Address, B256, Settlement};
use crate::Error;

sol! {
    #[sol(rpc)]
    interface IFiatToken {
        function isBlacklisted(address account) external view returns (bool);
        function paused() external view returns (bool);
    }
}

impl Settlement {
    pub async fn pays_out_to(&self, id: B256, to: Address) -> Result<bool, Error> {
        let vault = self
            .contract
            .vaultOf(id)
            .call()
            .await
            .map_err(Error::contract)?;
        let never = [
            self.contract(),
            self.railgun().await?,
            self.vault_logic().await?,
            vault,
        ];
        Ok(!to.is_zero() && !never.contains(&to))
    }

    pub async fn fiat_token_pays(
        &self,
        token: Address,
        parties: &[Address],
    ) -> Result<bool, Error> {
        let fiat = IFiatToken::new(token, &self.provider);
        if fiat.paused().call().await.map_err(Error::contract)? {
            return Ok(false);
        }
        for party in parties {
            let blacklisted = fiat.isBlacklisted(*party).call().await;
            if blacklisted.map_err(Error::contract)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
