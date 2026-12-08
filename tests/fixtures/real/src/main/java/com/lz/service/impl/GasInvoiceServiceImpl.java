package com.lz.service.impl;

import com.lz.dao.TFeeGasInvoiceHeaderMapper;
import java.util.List;

/**
 * 燃气发票抬头服务实现。
 */
public class GasInvoiceServiceImpl {

    @javax.annotation.Resource
    private TFeeGasInvoiceHeaderMapper feeGasInvoiceHeaderMapper;

    public Object detail(String companyId, String invoiceId) {
        return feeGasInvoiceHeaderMapper.selectById(companyId, invoiceId);
    }

    public List<Object> list(String companyId) {
        return this.feeGasInvoiceHeaderMapper.selectByCompany(companyId);
    }

    public int insert(Object record) {
        return feeGasInvoiceHeaderMapper.insertHeader(record);
    }

    public int update(Object record) {
        TFeeGasInvoiceHeaderMapper mapper = feeGasInvoiceHeaderMapper;
        return mapper.updateHeader(record);
    }

    /**
     * A local that is not a mapper must stay silent.
     */
    public int unrelated() {
        GasInvoiceServiceImpl other = new GasInvoiceServiceImpl();
        return other.update(null);
    }
}
